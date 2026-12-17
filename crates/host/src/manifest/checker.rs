//! Checkers: their identity, resolved specifications and one-shot runs against the prepared target.

use super::*;
use crate::operation;

impl Checker {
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
            input["host"] = host_command::identity(host)?;
        }
        let digest = json::json_digest(&input)?;
        Ok(ComponentIdentity {
            name: self.name.clone(),
            version: self.version.clone(),
            digest,
        })
    }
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
        workspace: &Path,
        prepared: &PreparedOutput,
        request: &CheckerRequest,
    ) -> Result<EvidenceItem, String> {
        self.ensure_current()?;
        if !is_name(&request.check) {
            return Err(format!("invalid checker check name {:?}", request.check));
        }
        if request.kind != "differential" && !json::is_extension_name(&request.kind) {
            return Err(format!("invalid checker check kind {:?}", request.kind));
        }
        let checker = self
            .checkers
            .get(&request.checker)
            .ok_or_else(|| format!("unknown checker {:?}", request.checker))?;
        let checker_id = checker.identity(&self.files, self.host.as_deref())?;
        let base = canonicalize(workspace)?;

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
            let path = resolve_prepared_artifact(&base, prepared, key)?;
            if !path.is_file() {
                return Err(format!(
                    "prepared artifact {} is missing or not a regular file",
                    path.display()
                ));
            }
            bound_artifacts.insert(key.clone(), json!(utf8_path(&path, key)?));
        }
        let bindings = json!({
            "files": bound_files,
            "lock_files": bound_locks,
            "artifacts": bound_artifacts,
        });

        let bound = self.resolve_checker_bound(unit, &base, prepared, request)?;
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
        let output = operation::run(
            &mut checker.command.command(
                &self.directory,
                &env::var_os("PATH").unwrap_or_default(),
                self.host.as_deref(),
                None,
            )?,
            "checker",
            req,
            OPERATION_TIMEOUT,
            operation::MAX_REPLY_BYTES,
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
        base: &Path,
        prepared: &PreparedOutput,
        request: &CheckerRequest,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut bound = BTreeMap::new();
        for key in request.bound_keys.iter().collect::<BTreeSet<_>>() {
            let digest = match key.as_str() {
                "manifest" => self.view_digest.clone(),
                "scenario-pool" => byte_digest(&self.pool(unit)?)?,
                "target-artifact" => {
                    let artifact = prepared.target_artifact.as_deref().ok_or(
                        "missing prepared target_artifact for binding \"target-artifact\"",
                    )?;
                    let path = resolve_prepared_artifact(base, prepared, artifact)?;
                    byte_digest(&path)?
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
                    let k = &key["prepared.".len()..];
                    let path = resolve_prepared_artifact(base, prepared, k)?;
                    byte_digest(&path)?
                }
                _ => return Err(format!("unsupported checker binding key {key:?}")),
            };
            bound.insert(key.clone(), digest);
        }
        Ok(bound)
    }
}

fn canonical_scenario_ids(scenario_ids: &[String]) -> Result<Vec<String>, String> {
    if scenario_ids.is_empty() {
        return Err("checker scenario_ids must not be empty".into());
    }
    let mut sorted = BTreeSet::new();
    for id in scenario_ids {
        if !json::is_digest(id) {
            return Err(format!("invalid checker scenario_id {id:?}"));
        }
        sorted.insert(id.clone());
    }
    Ok(sorted.into_iter().collect())
}
