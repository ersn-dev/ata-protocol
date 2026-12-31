//! Checker components of a manifest: parsing a target's `checkers`, their identities and
//! the one-shot `run_check` execution that stamps evidence.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::Path,
    process::Stdio,
};

use ata_types::{
    json::{
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    policy::{CheckScenarios, ToolCheckerSpec, is_binding_key},
    scenario::is_name,
    sides::{CheckerRequest, ComponentIdentity, EvidenceItem, EvidenceStatus},
};

use crate::{
    ToolSession,
    json::{self, Argv, Scope},
    manifest::{
        Bindings, Inputs, Manifest, PreparedOutput, Visible, canonical_scenario_ids,
        component_files, prepared_artifact, read_inputs, utf8_path,
    },
    operation,
    operation::{OPERATION_TIMEOUT, reply},
    prerequisite::Pins,
    process,
    snapshot::byte_digest,
};

/// A checker component (a target's `checkers` entry), invoked as a one-shot command.
pub(crate) struct Checker {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) kind: String,
    pub(crate) optional: bool,
    pub(crate) scenarios: CheckScenarios,
    pub(crate) bound: Vec<String>,
    pub(crate) bound_explicit: bool,
    pub(crate) command: Argv,
    pub(crate) files: BTreeSet<String>,
    pub(crate) input_files: BTreeSet<String>,
    pub(crate) input_locks: BTreeSet<String>,
    pub(crate) input_artifacts: BTreeSet<String>,
    pub(crate) slots: Json,
    /// The `checkers` entry as declared; part of the identity digest.
    pub(crate) entry: Json,
}

impl Checker {
    fn read(
        name: &str,
        json: &Json,
        directory: &Path,
        files: &Bindings,
        locks: &Bindings,
    ) -> Result<Self, String> {
        if !is_name(name) {
            return Err("invalid checker name".into());
        }
        let fields = json::fields(
            json,
            &["version", "command", "files"],
            &["slots", "inputs", "kind", "optional", "scenarios", "bound"],
            true,
        )?;
        let version = json::text(&fields["version"], "checker version")?.to_owned();
        let kind = match fields.get("kind") {
            None => format!("x-{name}"),
            Some(value) => {
                let kind = json::text(value, "checker kind")?;
                if kind != "differential"
                    && kind != "independence"
                    && !json::is_extension_name(kind)
                {
                    return Err(format!(
                        "checker kind must be \"differential\", \"independence\", or an x- extension name, got {kind:?}"
                    ));
                }
                kind.to_owned()
            }
        };
        let optional = match fields.get("optional") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or("checker optional must be a boolean")?,
        };
        let scenarios = match fields.get("scenarios") {
            None => CheckScenarios::Selection,
            Some(Json::String(s)) if s == "selection" => CheckScenarios::Selection,
            Some(Json::Array(items)) if !items.is_empty() => {
                let mut ids = Vec::with_capacity(items.len());
                let mut seen = BTreeSet::new();
                for item in items {
                    let id = item
                        .as_str()
                        .filter(|s| json::is_digest(s))
                        .ok_or("checker scenarios entries must be sha256 digests")?;
                    if !seen.insert(id) {
                        return Err(format!("duplicate checker scenario id {id:?}"));
                    }
                    ids.push(id.to_owned());
                }
                CheckScenarios::Explicit(ids)
            }
            Some(_) => {
                return Err(
                    "checker scenarios must be \"selection\" or a non-empty array of unique sha256 digests"
                        .into(),
                );
            }
        };
        let (bound, _) = component_files(&fields["files"], files, "checker", &fields["command"])?;
        let inputs = match fields.get("inputs") {
            None => Inputs::default(),
            Some(inputs) => {
                let visible = Visible {
                    files,
                    locks,
                    originals: None,
                    shared: None,
                };
                read_inputs(inputs, &visible, "checker")?
            }
        };
        let bound_explicit = fields.get("bound").is_some();
        let bound_keys = match fields.get("bound") {
            None => {
                let mut keys = Vec::new();
                for key in &inputs.files {
                    keys.push(format!("file.{key}"));
                }
                for key in &inputs.lock_files {
                    keys.push(format!("lock.{key}"));
                }
                for key in &inputs.artifacts {
                    keys.push(format!("prepared.{key}"));
                }
                keys.push("target-artifact".to_owned());
                keys
            }
            Some(raw_bound) => {
                let items = json::list(raw_bound, "checker bound")?;
                let mut keys = Vec::with_capacity(items.len());
                let mut seen = BTreeSet::new();
                for item in items {
                    let key = item
                        .as_str()
                        .filter(|k| is_binding_key(k))
                        .ok_or_else(|| format!("invalid checker binding key {item}"))?;
                    if !seen.insert(key) {
                        return Err(format!("duplicate checker binding key {key:?}"));
                    }
                    keys.push(key.to_owned());
                }
                keys
            }
        };
        let command = Argv::read(
            &fields["command"],
            directory,
            &Scope {
                files: bound
                    .iter()
                    .chain(&inputs.files)
                    .map(|key| (key.as_str(), &files[key]))
                    .collect(),
                paths: Vec::new(),
                artifacts: None,
            },
        )?;
        let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
        if !slots.is_object() {
            return Err("checker slots must be an object".into());
        }
        Ok(Self {
            name: name.to_owned(),
            version,
            kind,
            optional,
            scenarios,
            bound: bound_keys,
            bound_explicit,
            command,
            files: bound,
            input_files: inputs.files,
            input_locks: inputs.lock_files,
            input_artifacts: inputs.artifacts,
            slots,
            entry: json.clone(),
        })
    }

    /// `{name, version, digest}` with `digest` over the declared entry and the digests of the
    /// checker's `files`, so editing its command, slots, inputs or extensions changes it. A
    /// checker run by the host also covers the host identity, so a host upgrade changes it.
    pub(crate) fn identity(
        &self,
        files: &Bindings,
        host: Option<&Path>,
    ) -> Result<ComponentIdentity, String> {
        let mut map = BTreeMap::new();
        for key in &self.files {
            map.insert(key.clone(), byte_digest(&files[key])?);
        }
        let mut input = json!({"entry": self.entry, "files": map});
        if self.command.names_host() {
            let host = host.ok_or("host checker without a host executable")?;
            input["host"] = process::identity(host)?;
        }
        let digest = json::json_digest(&input)?;
        Ok(ComponentIdentity {
            name: self.name.clone(),
            version: self.version.clone(),
            digest,
        })
    }
}

pub(crate) fn read_checkers(
    checkers: &Json,
    directory: &Path,
    files: &Bindings,
    locks: &Bindings,
) -> Result<BTreeMap<String, Checker>, String> {
    let mut map = BTreeMap::new();
    for (name, entry) in checkers.as_object().ok_or("checkers must be an object")? {
        let checker = Checker::read(name, entry, directory, files, locks)
            .map_err(|err| format!("checker {name:?}: {err}"))?;
        map.insert(name.clone(), checker);
    }
    Ok(map)
}

impl Manifest {
    pub(crate) fn checkers(&self) -> Result<Vec<ComponentIdentity>, String> {
        self.ensure_current()?;
        self.checkers
            .values()
            .map(|checker| checker.identity(&self.files, self.host.as_deref()))
            .collect()
    }

    pub(crate) fn checker_specs(&self) -> Result<Vec<ToolCheckerSpec>, String> {
        self.checker_specs_with_target_artifact(true)
    }

    pub(crate) fn checker_specs_with_target_artifact(
        &self,
        has_target_artifact: bool,
    ) -> Result<Vec<ToolCheckerSpec>, String> {
        self.ensure_current()?;
        self.checkers
            .values()
            .map(|checker| {
                let identity = checker.identity(&self.files, self.host.as_deref())?;
                let bound = if checker.bound_explicit || has_target_artifact {
                    checker.bound.clone()
                } else {
                    checker
                        .bound
                        .iter()
                        .filter(|key| key.as_str() != "target-artifact")
                        .cloned()
                        .collect()
                };
                Ok(ToolCheckerSpec {
                    name: checker.name.clone(),
                    kind: checker.kind.clone(),
                    optional: checker.optional,
                    scenarios: checker.scenarios.clone(),
                    bound,
                    identity,
                })
            })
            .collect()
    }

    pub(crate) fn run_checker(
        &self,
        unit: &str,
        session: &ToolSession,
        prepared: &PreparedOutput,
        request: &CheckerRequest,
        pins: &Pins,
    ) -> Result<EvidenceItem, String> {
        self.ensure_current()?;
        if !is_name(&request.check) {
            return Err(format!("invalid checker check name {:?}", request.check));
        }
        if request.kind != "differential"
            && request.kind != "independence"
            && !json::is_extension_name(&request.kind)
        {
            return Err(format!("invalid checker check kind {:?}", request.kind));
        }
        let checker = self
            .checkers
            .get(&request.checker)
            .ok_or_else(|| format!("unknown checker {:?}", request.checker))?;
        let checker_id = checker.identity(&self.files, self.host.as_deref())?;

        let mut bound_files = Map::new();
        for key in checker.files.iter().chain(&checker.input_files) {
            let path = &self.files[key];
            if !path.is_file() {
                return Err(format!(
                    "bound file {} is missing or not a regular file",
                    path.display()
                ));
            }
            bound_files.insert(key.clone(), json!(utf8_path(path, key)?));
        }
        let mut bound_locks = Map::new();
        for key in &checker.input_locks {
            let path = &self.locks[key];
            if !path.is_file() {
                return Err(format!(
                    "bound lock_file {} is missing or not a regular file",
                    path.display()
                ));
            }
            bound_locks.insert(key.clone(), json!(utf8_path(path, key)?));
        }
        let mut bound_artifacts = Map::new();
        for key in &checker.input_artifacts {
            let artifact = prepared_artifact(&session.root, &session.workspace, prepared, key)?;
            if artifact.is_folder {
                // The request has no place for the names that are left out of a bound folder.
                return Err(format!(
                    "prepared artifact {key:?} is a folder; a checker can receive files only"
                ));
            }
            bound_artifacts.insert(key.clone(), json!(utf8_path(&artifact.path, key)?));
        }
        let bindings = json!({
            "files": bound_files,
            "lock_files": bound_locks,
            "artifacts": bound_artifacts,
        });

        let bound = self.resolve_checker_bound(unit, session, prepared, request)?;
        let sorted_ids = canonical_scenario_ids(&request.scenario_ids)?;
        let scenarios_digest = json::json_digest(&json!(sorted_ids))?;

        let req = json!({
            "schema": "urn:ata-protocol:schema:checker-request:0",
            "check": request.check,
            "kind": request.kind,
            "checker": checker_id,
            "scenario_ids": sorted_ids,
            "bound": bound,
            "slots": checker.slots,
            "bindings": bindings,
        });
        let mut process = checker.command.command(
            &self.directory,
            &env::var_os("PATH").unwrap_or_default(),
            self.host.as_deref(),
            None,
            pins,
        )?;
        // A checker runs inputs that may be hidden, so its stderr is dropped, never kept.
        process.stderr(Stdio::null());
        let output = operation::run(
            &mut process,
            "checker",
            Some(req),
            OPERATION_TIMEOUT,
            operation::MAX_REPLY_BYTES,
            Ok,
        )?;
        let ok = reply("checker", &output)?;
        validate_plain(&ok)?;
        let fields = json::fields(&ok, &["claim", "status"], &[], true)?;
        json::validate_extensions(fields)?;
        let claim = json::text(&fields["claim"], "checker claim")?.to_owned();
        let status = match fields["status"].as_str() {
            Some("pass") => EvidenceStatus::Pass,
            Some("fail") => EvidenceStatus::Fail,
            _ => return Err("checker status must be \"pass\" or \"fail\"".into()),
        };
        Ok(EvidenceItem {
            schema: "urn:ata-protocol:schema:evidence:1".to_owned(),
            check: Some(request.check.clone()),
            kind: request.kind.clone(),
            claim,
            scenarios_digest,
            checker: checker_id,
            bound,
            status,
        })
    }

    fn resolve_checker_bound(
        &self,
        unit: &str,
        session: &ToolSession,
        prepared: &PreparedOutput,
        request: &CheckerRequest,
    ) -> Result<BTreeMap<String, String>, String> {
        let artifact_digest =
            |key: &str| self.artifact_digest(&session.root, &session.workspace, prepared, key);
        let mut bound = BTreeMap::new();
        for key in request.bound_keys.iter().collect::<BTreeSet<_>>() {
            let digest = match key.as_str() {
                "manifest" => self.view_digest.clone(),
                "host" => {
                    let identity = match &self.host {
                        Some(_) => self.host_identity()?,
                        None => process::identity(&process::executable()?)?,
                    };
                    json::json_digest(&identity)?
                }
                "scenario-pool" => byte_digest(&self.pool(unit)?)?,
                "target-artifact" => {
                    let artifact = prepared.target_artifact.as_deref().ok_or(
                        "missing prepared target_artifact for binding \"target-artifact\"",
                    )?;
                    artifact_digest(artifact)?
                }
                "baseline-set" | "contract" | "policy" => {
                    let value = request
                        .kernel_bound
                        .get(key)
                        .ok_or_else(|| format!("missing kernel binding {key:?}"))?;
                    if !json::is_digest(value) {
                        return Err(format!("invalid digest for kernel binding {key:?}"));
                    }
                    value.clone()
                }
                _ if key.strip_prefix("file.").is_some_and(is_name) => {
                    let k = &key["file.".len()..];
                    let path = self
                        .files
                        .get(k)
                        .ok_or_else(|| format!("unknown bound file key {key:?}"))?;
                    byte_digest(path)?
                }
                _ if key.strip_prefix("lock.").is_some_and(is_name) => {
                    let k = &key["lock.".len()..];
                    let path = self
                        .locks
                        .get(k)
                        .ok_or_else(|| format!("unknown bound lock key {key:?}"))?;
                    byte_digest(path)?
                }
                _ if key.strip_prefix("prepared.").is_some_and(is_name) => {
                    artifact_digest(&key["prepared.".len()..])?
                }
                _ if key.strip_prefix("shared.").is_some_and(is_name) => {
                    self.shared_digest(&session.root, &key["shared.".len()..])?
                }
                _ => return Err(format!("unsupported checker binding key {key:?}")),
            };
            bound.insert(key.clone(), digest);
        }
        Ok(bound)
    }
}

#[cfg(test)]
mod tests {
    use ata_types::json::serde_json::json;

    use crate::manifest::tests::inc_fixture;

    #[test]
    fn tool_defaults_policy_may_differ_and_checker_specs_parse_and_validate() {
        use ata_types::policy::{
            CheckScenarios, ToolCopyScanDefaults, ToolPolicyDefaults, ToolSealedDefaults,
        };
        use ata_types::sides::TargetSide;

        let (temp, tool) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["policy"] = json!({
                "hidden_count": 2,
                "sealed": { "batch_size": 5, "strict_batch_size": 25 },
                "copy_scan": { "enabled": true, "ignore": ["gen/"] },
                "x-note": "target-level"
            });
            manifest["targets"]["target"]["sources"] = json!({
                "original": {
                    "may_differ": {
                        "err-msg": "after-call:$.result.error.message"
                    },
                    "policy": {
                        "sealed": { "batch_size": 8 },
                        "copy_scan": { "ignore": ["vendor/"] }
                    }
                }
            });
            manifest["targets"]["target"]["checkers"] = json!({
                "lint": {
                    "version": "1.0.0",
                    "command": ["python3", {"file": "driver"}],
                    "files": ["driver"],
                    "inputs": { "files": ["pool"], "lock_files": ["deps"], "artifacts": ["bin"] }
                },
                "slow-check": {
                    "version": "2.0.0",
                    "kind": "independence",
                    "optional": true,
                    "scenarios": "selection",
                    "bound": ["baseline-set", "target-artifact"],
                    "command": ["python3", {"file": "driver"}],
                    "files": ["driver"]
                }
            });
        });
        let tool = tool.unwrap();

        // Policy merges target + combination field-by-field.
        let merged = tool.policy_for("original").expect("merged policy");
        assert_eq!(
            merged,
            ToolPolicyDefaults {
                hidden_count: Some(2),
                sealed: Some(ToolSealedDefaults {
                    batch_size: Some(8),
                    strict_batch_size: Some(25),
                }),
                copy_scan: Some(ToolCopyScanDefaults {
                    enabled: Some(true),
                    ignore: Some(vec!["vendor/".into()]),
                }),
            }
        );

        // may_differ rules parsed as scenario-wide MayDiffer rules.
        let rules = tool.may_differ_for("original");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, "err-msg");
        assert_eq!(rules[0].path.render(), "after-call:$.result.error.message");

        // Checker specs default kind/optional/scenarios/bound when omitted.
        let specs = tool.checker_specs().unwrap();
        assert_eq!(specs.len(), 2);
        let lint = specs.iter().find(|s| s.name == "lint").unwrap();
        assert_eq!(lint.kind, "x-lint");
        assert!(!lint.optional);
        assert_eq!(lint.scenarios, CheckScenarios::Selection);
        assert_eq!(
            lint.bound,
            vec![
                "file.pool".to_owned(),
                "lock.deps".to_owned(),
                "prepared.bin".to_owned(),
                "target-artifact".to_owned(),
            ]
        );
        let slow = specs.iter().find(|s| s.name == "slow-check").unwrap();
        assert_eq!(slow.kind, "independence");
        assert!(slow.optional);
        assert_eq!(slow.bound, vec!["baseline-set", "target-artifact"]);

        // TargetSide default_* methods delegate cleanly.
        let session = crate::ToolSession {
            root: temp.path().to_owned(),
            workspace: temp.path().join("migrated"),
            target: "target".into(),
            source: None,
        };
        let target = tool.target(session);
        assert_eq!(target.default_policy("original"), Some(merged));
        assert_eq!(target.default_may_differ("original").len(), 1);
        assert_eq!(target.default_checkers().unwrap().len(), 2);

        // Reject root path in may_differ.
        let (_t, bad_root) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["sources"] = json!({
                "original": {
                    "may_differ": { "root": "after-call:$" }
                }
            });
        });
        assert!(
            bad_root
                .err()
                .unwrap()
                .contains("cannot select a whole point root")
        );

        // Reject unknown policy key.
        let (_t, bad_pol) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["policy"] = json!({ "unknown_key": 1 });
        });
        assert!(bad_pol.err().unwrap().contains("unexpected member"));
    }
}
