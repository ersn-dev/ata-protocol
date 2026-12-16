use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ata_types::{
    contract::{CompareSettings, Path as ContractPath, Rule},
    json::{
        canonical_json, digest,
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    policy::{
        CheckScenarios, ToolCheckerSpec, ToolCopyScanDefaults, ToolPolicyDefaults,
        ToolSealedDefaults, is_binding_key,
    },
    scenario::is_name,
    sides::{CheckerRequest, ComponentIdentity, DiscoveredUnit, EvidenceItem, EvidenceStatus},
    state::{SnapshotFileEntry, StagedObject, TOOL_SNAPSHOT_SCHEMA, ToolSnapshot},
    value::safe_uint,
};

use crate::{
    ToolSession, contribution, host_command,
    json::{self, Argv, Scope},
    operation,
};

const SCHEMA: &str = "urn:ata-protocol:schema:manifest:0";
const OPERATION_TIMEOUT: Duration = Duration::from_secs(300);
const CONTEXT_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct PoolEntry {
    pub(crate) binding: String,
    pub(crate) source: String,
}

#[derive(Default)]
pub(crate) struct SourceCombination {
    pub(crate) compare: Option<CompareSettings>,
    pub(crate) may_differ: Vec<Rule>,
    pub(crate) policy: Option<ToolPolicyDefaults>,
}

pub(crate) struct Manifest {
    pub(crate) name: String,
    pub(crate) version: String,
    /// All declared sources mapped to their original-side drivers.
    pub(crate) sources: BTreeMap<String, Driver>,
    /// The resolved session target name.
    pub(crate) target_name: String,
    /// Target-level policy defaults declared under `targets.<R>.policy`.
    pub(crate) target_policy: Option<ToolPolicyDefaults>,
    /// Sources accepted by the resolved target, mapped to optional tool-level combination defaults.
    pub(crate) accepted_sources: BTreeMap<String, SourceCombination>,
    path: PathBuf,
    directory: PathBuf,
    /// Digest of the manifest view: the canonical manifest with `targets` reduced to the
    /// resolved target's section (tool protocol §5.3).
    view_digest: String,
    discover: Operation,
    prepare: Operation,
    context: Option<Operation>,
    pub(crate) target: Driver,
    checkers: BTreeMap<String, Checker>,
    /// The visible `files`: the top level plus the resolved target section's.
    files: Bindings,
    /// The visible `lock_files`: the top level plus the resolved target section's.
    locks: Bindings,
    /// Manifest-relative portable paths of all files bound by this manifest view (for snapshotting).
    bound_rel_paths: BTreeSet<String>,
    originals: Bindings,
    pools: BTreeMap<String, PoolEntry>,
    /// The host executable, resolved only when some command names the host (`ata`).
    host: Option<PathBuf>,
}

/// A tool operation entry: its composition and the `slots` every stage's request carries.
struct Operation {
    mode: Mode,
    slots: Json,
}

/// A tool operation's composition mode (tool protocol §3.2). `Append` is valid for `context` only.
enum Mode {
    Command(Argv),
    Refine { base: Argv, command: Argv },
    Append { base: Argv, path: PathBuf },
}

impl Operation {
    fn names_host(&self) -> bool {
        match &self.mode {
            Mode::Command(command) | Mode::Append { base: command, .. } => command.names_host(),
            Mode::Refine { base, command } => base.names_host() || command.names_host(),
        }
    }
}

pub(crate) struct Driver {
    pub(crate) name: String,
    pub(crate) version: String,
    /// `batch` or `sequence`: read only by the runner, never by the kernel.
    pub(crate) execution: String,
    /// Observation components declared in the `observations` slot.
    pub(crate) observations: Vec<String>,
    command: Argv,
    /// Implementation and input `files` keys; their bytes bind the side's revision.
    files: BTreeSet<String>,
    /// Input `lock_files` keys; on the original side their bytes bind the original revision.
    locks: BTreeSet<String>,
    /// Input prepared `artifacts` keys, resolved after `prepare` (target side only).
    artifacts: BTreeSet<String>,
    pub(crate) slots: Json,
    /// `initialize` bindings: resolved `files` and `lock_files`; `artifacts` are added at launch.
    bindings: Json,
    env: BTreeMap<String, String>,
    config_digest: String,
}

/// A checker component (a target's `checkers` entry), invoked as a one-shot command.
pub(crate) struct Checker {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) kind: String,
    pub(crate) optional: bool,
    pub(crate) scenarios: CheckScenarios,
    pub(crate) bound: Vec<String>,
    pub(crate) bound_explicit: bool,
    command: Argv,
    files: BTreeSet<String>,
    input_files: BTreeSet<String>,
    input_locks: BTreeSet<String>,
    input_artifacts: BTreeSet<String>,
    pub(crate) slots: Json,
    /// The `checkers` entry as declared; part of the identity digest.
    entry: Json,
}

type Bindings = BTreeMap<String, PathBuf>;

/// Validated `prepare` operation output: workspace-relative artifacts and optional `target_artifact`.
pub(crate) struct PreparedOutput {
    pub(crate) artifacts: Bindings,
    pub(crate) target_artifact: Option<String>,
}

impl Manifest {
    pub(crate) fn read(
        path: PathBuf,
        expected: Option<&str>,
        target: Option<&str>,
    ) -> Result<Self, String> {
        let json = json::parse(&json::read(&path)?)?;
        validate_plain(&json)?;
        let fields = json::fields(
            &json,
            &[
                "schema",
                "name",
                "version",
                "operations",
                "sources",
                "targets",
                "files",
                "scenario_pools",
            ],
            &["lock_files", "required_commands", "original_files"],
            true,
        )?;
        if fields["schema"] != SCHEMA {
            return Err("unsupported tool manifest schema".into());
        }
        let manifest_name = json::text(&fields["name"], "manifest name")?;
        if let Some(expected) = expected {
            if manifest_name != expected || !is_name(expected) {
                return Err(format!(
                    "manifest name must match the installed name {expected:?}"
                ));
            }
        } else if !is_name(manifest_name) {
            return Err(format!("invalid manifest name {manifest_name:?}"));
        }
        require_empty(fields.get("required_commands"), "required_commands")?;
        let directory = path
            .parent()
            .ok_or("manifest needs a parent directory")?
            .to_owned();
        let mut bound_rel_paths = BTreeSet::new();
        let files = bindings(
            &fields["files"],
            Some(&directory),
            Some(&mut bound_rel_paths),
        )?;
        let locks = fields
            .get("lock_files")
            .map(|value| bindings(value, Some(&directory), Some(&mut bound_rel_paths)))
            .transpose()?
            .unwrap_or_default();
        let operations = json::fields(&fields["operations"], &["discover"], &["context"], false)?;
        let operation = |name: &str| {
            operations
                .get(name)
                .map(|entry| operation_entry(entry, name == "context", &directory, &files, &locks))
                .transpose()
                .map_err(|err| format!("{name} operation: {err}"))
        };
        let discover = operation("discover")?.expect("required operation");
        let context = operation("context")?;

        let raw_sources = fields["sources"]
            .as_object()
            .ok_or("sources must be an object")?;
        if raw_sources.is_empty() {
            return Err("sources must declare at least one source".into());
        }
        let mut sources = BTreeMap::new();
        for (source_name, source_value) in raw_sources {
            if !is_name(source_name) {
                return Err(format!("invalid source name {source_name:?}"));
            }
            let source_fields = json::fields(source_value, &["driver"], &[], true)
                .map_err(|err| format!("source {source_name:?}: {err}"))?;
            let driver = Driver::read(&source_fields["driver"], &directory, &files, &locks)
                .map_err(|err| format!("source {source_name:?} driver: {err}"))?;
            if !driver.artifacts.is_empty() {
                return Err(format!(
                    "source {source_name:?} driver: inputs cannot name prepared artifacts"
                ));
            }
            sources.insert(source_name.clone(), driver);
        }

        let targets = fields["targets"]
            .as_object()
            .ok_or("targets must be an object")?;
        if let Some(name) = targets.keys().find(|name| !is_name(name)) {
            return Err(format!("invalid target name {name:?}"));
        }
        let declared = || targets.keys().cloned().collect::<Vec<_>>().join(", ");
        let target_name = match target {
            Some(name) if targets.contains_key(name) => name.to_owned(),
            Some(name) => {
                return Err(format!(
                    "target {name:?} is not declared; declared targets: {}",
                    declared()
                ));
            }
            None if targets.len() == 1 => targets.keys().next().expect("one target").clone(),
            None if targets.is_empty() => return Err("targets must declare a target".into()),
            None => {
                return Err(format!(
                    "the manifest declares several targets; choose one of: {}",
                    declared()
                ));
            }
        };
        let section = json::fields(
            &targets[&target_name],
            &["prepare", "driver"],
            &["checkers", "files", "lock_files", "sources", "policy"],
            true,
        )
        .map_err(|err| format!("target {target_name:?}: {err}"))?;
        let in_target = |err: String| format!("target {target_name:?}: {err}");
        let target_policy = section
            .get("policy")
            .map(read_policy_defaults)
            .transpose()
            .map_err(|err| in_target(format!("policy: {err}")))?;
        let mut accepted_sources = BTreeMap::new();
        if let Some(accepted) = section.get("sources") {
            let accepted = accepted
                .as_object()
                .ok_or_else(|| in_target("sources must be an object".into()))?;
            for (name, combination) in accepted {
                if !sources.contains_key(name) {
                    return Err(in_target(format!(
                        "sources names undeclared source {name:?}"
                    )));
                }
                let combo =
                    json::fields(combination, &[], &["compare", "may_differ", "policy"], true)
                        .map_err(|err| in_target(format!("source {name:?}: {err}")))?;
                let compare = combo
                    .get("compare")
                    .map(CompareSettings::from_json)
                    .transpose()
                    .map_err(|err| in_target(format!("source {name:?}: compare: {err}")))?;
                let may_differ = combo
                    .get("may_differ")
                    .map(read_may_differ)
                    .transpose()
                    .map_err(|err| in_target(format!("source {name:?}: may_differ: {err}")))?
                    .unwrap_or_default();
                let policy = combo
                    .get("policy")
                    .map(read_policy_defaults)
                    .transpose()
                    .map_err(|err| in_target(format!("source {name:?}: policy: {err}")))?;
                accepted_sources.insert(
                    name.clone(),
                    SourceCombination {
                        compare,
                        may_differ,
                        policy,
                    },
                );
            }
            if accepted_sources.is_empty() {
                return Err(in_target(
                    "sources must accept at least one declared source".into(),
                ));
            }
        } else {
            for name in sources.keys() {
                accepted_sources.insert(name.clone(), SourceCombination::default());
            }
        }
        let mut visible = |member: &str, top: &Bindings| -> Result<Bindings, String> {
            let mut merged = top.clone();
            let Some(value) = section.get(member) else {
                return Ok(merged);
            };
            for (key, path) in
                bindings(value, Some(&directory), Some(&mut bound_rel_paths)).map_err(in_target)?
            {
                if merged.insert(key.clone(), path).is_some() {
                    return Err(in_target(format!(
                        "{member} key {key:?} repeats a top-level key"
                    )));
                }
            }
            Ok(merged)
        };
        let visible_files = visible("files", &files)?;
        let visible_locks = visible("lock_files", &locks)?;
        let prepare = operation_entry(
            &section["prepare"],
            false,
            &directory,
            &visible_files,
            &visible_locks,
        )
        .map_err(|err| in_target(format!("prepare operation: {err}")))?;
        let target = Driver::read(
            &section["driver"],
            &directory,
            &visible_files,
            &visible_locks,
        )
        .map_err(|err| in_target(format!("driver: {err}")))?;
        let checkers = section
            .get("checkers")
            .map(|entries| read_checkers(entries, &directory, &visible_files, &visible_locks))
            .transpose()
            .map_err(in_target)?
            .unwrap_or_default();
        let originals = fields
            .get("original_files")
            .map(|value| bindings(value, None, None))
            .transpose()?
            .unwrap_or_default();
        let single_source =
            (sources.len() == 1).then(|| sources.keys().next().expect("nonempty sources").clone());
        let mut pools = BTreeMap::new();
        for (unit, entry) in fields["scenario_pools"]
            .as_object()
            .ok_or("expected a scenario_pools map of unit ids to file bindings")?
        {
            if !is_name(unit) {
                return Err(format!("invalid unit name in scenario_pools: {unit:?}"));
            }
            let (binding, source) = if let Some(binding) = entry.as_str() {
                let Some(source) = &single_source else {
                    return Err(format!(
                        "scenario_pools entry for {unit:?} must specify {{\"pool\", \"source\"}} when multiple sources are declared"
                    ));
                };
                if binding.is_empty() {
                    return Err(format!(
                        "scenario pool file binding for {unit:?} must be a nonempty string"
                    ));
                }
                (binding.to_owned(), source.clone())
            } else if entry.is_object() {
                let obj = json::fields(entry, &["pool", "source"], &[], true)
                    .map_err(|err| format!("scenario_pools[{unit:?}]: {err}"))?;
                let binding = json::text(&obj["pool"], "scenario pool file binding")?.to_owned();
                let source = json::text(&obj["source"], "scenario pool source")?.to_owned();
                if !sources.contains_key(&source) {
                    return Err(format!(
                        "scenario_pools[{unit:?}] names undeclared source {source:?}"
                    ));
                }
                (binding, source)
            } else {
                return Err(format!(
                    "scenario_pools[{unit:?}] must be a file binding name or {{\"pool\", \"source\"}} object"
                ));
            };
            if !files.contains_key(&binding) {
                return Err(format!(
                    "invalid unit or unknown pool binding for {unit:?}: {binding:?}"
                ));
            }
            pools.insert(unit.clone(), PoolEntry { binding, source });
        }
        // Only the manifest view is parsed, so this covers exactly its commands.
        let names_host = [&discover, &prepare]
            .into_iter()
            .chain(&context)
            .any(Operation::names_host)
            || sources
                .values()
                .chain(std::iter::once(&target))
                .any(|driver| driver.command.names_host())
            || checkers
                .values()
                .any(|checker| checker.command.names_host());
        let host = names_host.then(host_command::executable).transpose()?;
        let version = json::text(&fields["version"], "version")?.to_owned();
        let name = manifest_name.to_owned();
        Ok(Self {
            name,
            version,
            sources,
            view_digest: view_digest(json, &target_name)?,
            target_name,
            target_policy,
            accepted_sources,
            path,
            directory,
            discover,
            prepare,
            context,
            target,
            checkers,
            files: visible_files,
            locks: visible_locks,
            bound_rel_paths,
            originals,
            pools,
            host,
        })
    }

    /// Capture this manifest and all its bound files as a content-addressed tool snapshot.
    pub(crate) fn capture_snapshot(&self) -> Result<(ToolSnapshot, Vec<StagedObject>), String> {
        self.ensure_current()?;
        let manifest_bytes = json::read(&self.path)?;
        let manifest_digest = digest(&manifest_bytes);
        let mut by_digest: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        by_digest.insert(manifest_digest.clone(), manifest_bytes);

        let mut file_entries = Vec::with_capacity(self.bound_rel_paths.len());
        for rel_path in &self.bound_rel_paths {
            let abs_path = json::manifest_path(&self.directory, rel_path)?;
            if !abs_path.is_file() {
                return Err(format!(
                    "bound file {} is missing or not a regular file",
                    abs_path.display()
                ));
            }
            let bytes = json::read(&abs_path)?;
            let file_digest = digest(&bytes);
            let executable = is_executable(&abs_path);
            by_digest.entry(file_digest.clone()).or_insert(bytes);
            file_entries.push(SnapshotFileEntry {
                path: rel_path.clone(),
                digest: file_digest,
                executable,
            });
        }

        let snapshot = ToolSnapshot {
            schema: TOOL_SNAPSHOT_SCHEMA.to_owned(),
            manifest: manifest_digest,
            files: file_entries,
        };
        let descriptor_text = snapshot.to_canonical();
        let descriptor_digest = digest(&descriptor_text);
        let mut objects: Vec<StagedObject> = by_digest
            .into_iter()
            .map(|(d, b)| StagedObject::bytes(d, b))
            .collect();
        objects.push(StagedObject::text(descriptor_digest, descriptor_text));
        Ok((snapshot, objects))
    }

    pub(crate) fn original_file_paths(&self) -> Vec<(String, PathBuf)> {
        self.originals
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// The host identity `{version, digest}`; only a manifest naming the host has one.
    fn host_identity(&self) -> Result<Json, String> {
        host_command::identity(
            self.host
                .as_deref()
                .ok_or("the manifest names no host command")?,
        )
    }

    pub(crate) fn discover(&self, session: &Json) -> Result<Vec<DiscoveredUnit>, String> {
        let parse_units = |reply: &Json| -> Result<Vec<DiscoveredUnit>, String> {
            let result = json::fields(reply, &["units"], &[], true)?;
            let single_source = (self.sources.len() == 1).then(|| {
                self.sources
                    .keys()
                    .next()
                    .expect("nonempty sources")
                    .as_str()
            });
            let mut units = Vec::new();
            for item in json::list(&result["units"], "discovered units")? {
                let (id, source) = if let Some(id) = item.as_str() {
                    let Some(source) = single_source else {
                        return Err(format!(
                            "discover returned bare unit {id:?} but manifest declares multiple sources"
                        ));
                    };
                    if id.is_empty() {
                        return Err("unit id must be a nonempty string".into());
                    }
                    (id.to_owned(), source.to_owned())
                } else if item.is_object() {
                    let obj = json::fields(item, &["id", "source"], &[], true)?;
                    let id = json::text(&obj["id"], "unit id")?.to_owned();
                    let source = json::text(&obj["source"], "unit source")?.to_owned();
                    if !self.sources.contains_key(&source) {
                        return Err(format!(
                            "discover returned undeclared source {source:?} for unit {id:?}"
                        ));
                    }
                    (id, source)
                } else {
                    return Err(
                        "discovered unit must be a string or {\"id\", \"source\"} object".into(),
                    );
                };
                let entry = self
                    .pools
                    .get(&id)
                    .ok_or_else(|| format!("no scenario pool for unit {id:?}"))?;
                if entry.source != source {
                    return Err(format!(
                        "discover reported source {source:?} for unit {id:?}, but scenario_pools assigns {:?}",
                        entry.source
                    ));
                }
                units.push(DiscoveredUnit { id, source });
            }
            Ok(units)
        };
        let request = operation_request("discover", session, None);
        let reply = self.compose("discover", &self.discover, request, |r| {
            parse_units(r).map(drop)
        })?;
        parse_units(&reply)
    }

    pub(crate) fn prepare(&self, session: &Json, unit: &str) -> Result<PreparedOutput, String> {
        let request = operation_request("prepare", session, Some(unit));
        let check = |reply: &Json| prepared_output(reply).map(drop);
        prepared_output(&self.compose("prepare", &self.prepare, request, check)?)
    }

    pub(crate) fn context(
        &self,
        session: &ToolSession,
        unit: String,
        envelope: Json,
    ) -> Result<Option<Json>, String> {
        let Some(context) = &self.context else {
            return Ok(None);
        };
        let session = session.operation_input()?;
        let request =
            json!({"operation":"context", "session":session, "unit":unit, "context":envelope});
        let payload = self.compose("context", context, request, |output| {
            contribution::check_context_size(output)?;
            contribution::validate(output)
        })?;
        contribution::check_context_size(&payload)?;
        contribution::stamp(&self.name, payload).map(Some)
    }

    /// Run an operation in its composition mode; every stage's request carries the entry's
    /// `slots`. `check` validates the default stage's output before a refinement sees it; the
    /// caller validates the returned payload.
    fn compose(
        &self,
        name: &str,
        operation: &Operation,
        mut request: Json,
        check: impl Fn(&Json) -> Result<(), String>,
    ) -> Result<Json, String> {
        request["slots"] = operation.slots.clone();
        let run = |command, request| self.invoke_request(name, command, request);
        match &operation.mode {
            Mode::Command(command) => run(command, request),
            Mode::Refine { base, command } => {
                let output = run(base, request.clone())?;
                check(&output)?;
                let mut refinement = request;
                refinement["default_output"] = output;
                run(command, refinement)
            }
            Mode::Append { base, path } => {
                let body = read_append(path)?;
                let mut output = run(base, request)?;
                check(&output)?;
                output
                    .as_object_mut()
                    .expect("validated contribution")
                    .entry("text".to_owned())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .expect("validated text array")
                    .push(body);
                Ok(output)
            }
        }
    }

    fn invoke_request(
        &self,
        operation: &str,
        command: &Argv,
        request: Json,
    ) -> Result<Json, String> {
        self.ensure_current()?;
        let timeout = if operation == "context" {
            CONTEXT_TIMEOUT
        } else {
            OPERATION_TIMEOUT
        };
        let output = operation::run(
            &mut command.command(
                &self.directory,
                &env::var_os("PATH").unwrap_or_default(),
                self.host.as_deref(),
                None,
            )?,
            operation,
            request,
            timeout,
            operation::MAX_REPLY_BYTES,
        )?;
        let reply = reply(operation, &output)?;
        validate_plain(&reply)?;
        Ok(reply)
    }

    pub(crate) fn pool(&self, unit: &str) -> Result<PathBuf, String> {
        let entry = self
            .pools
            .get(unit)
            .ok_or_else(|| format!("no scenario pool for unit {unit:?}"))?;
        Ok(self.files[&entry.binding].clone())
    }

    pub(crate) fn source_driver(&self, source: &str) -> Result<&Driver, String> {
        self.sources
            .get(source)
            .ok_or_else(|| format!("unknown source {source:?}"))
    }

    /// The driver's process; `bindings` are its resolved `initialize` bindings, whose
    /// `artifacts` a command referencing a prepared artifact launches or passes.
    pub(crate) fn command(&self, driver: &Driver, bindings: &Json) -> Result<Command, String> {
        let mut command = driver.command.command(
            &self.directory,
            &driver.search_path(),
            self.host.as_deref(),
            bindings["artifacts"].as_object(),
        )?;
        command.envs(&driver.env);
        Ok(command)
    }

    /// The driver's `initialize` bindings, with its input artifacts resolved in the workspace.
    /// Only the target side has prepared artifacts; the original driver cannot declare any.
    pub(crate) fn driver_bindings(
        &self,
        driver: &Driver,
        prepared: Option<(&Path, &PreparedOutput)>,
    ) -> Result<Json, String> {
        let mut bindings = driver.bindings.clone();
        if driver.artifacts.is_empty() {
            return Ok(bindings);
        }
        let (workspace, prepared) =
            prepared.ok_or("driver input artifacts need a prepared target")?;
        let base = canonicalize(workspace)?;
        for key in &driver.artifacts {
            let path = resolve_prepared_artifact(&base, prepared, key)?;
            if !path.is_file() {
                return Err(format!(
                    "prepared artifact {} is missing or not a regular file",
                    path.display()
                ));
            }
            bindings["artifacts"][key] = json!(utf8_path(&path, key)?);
        }
        Ok(bindings)
    }

    /// Refuse a change to the manifest view since binding; other targets may change.
    pub(crate) fn ensure_current(&self) -> Result<(), String> {
        let json = json::parse(&json::read(&self.path)?)?;
        validate_plain(&json)?;
        if view_digest(json, &self.target_name).ok().as_ref() != Some(&self.view_digest) {
            return Err("tool manifest changed after binding".into());
        }
        Ok(())
    }

    /// The baseline's original revision: original-side inputs only (tool protocol §5.3). No
    /// manifest digest or target-side binding enters it, so target edits leave baselines valid.
    pub(crate) fn original_revision(
        &self,
        root: &Path,
        source: &str,
        pool: &[u8],
    ) -> Result<String, String> {
        let driver = self.source_driver(source)?;
        let mut original = BTreeMap::new();
        hash_bindings(&mut original, &self.originals, Some(root), "original.")?;
        for key in &driver.files {
            original.insert(format!("file.{key}"), byte_digest(&self.files[key])?);
        }
        for key in &driver.locks {
            original.insert(format!("lock.{key}"), byte_digest(&self.locks[key])?);
        }
        let mut revision = json!({"format":"point/0", "driver":driver.config_digest, "files":original, "scenario-pool":digest(pool)});
        if driver.command.names_host() {
            // The host runs the original side: its identity is part of the recording.
            revision["host"] = self.host_identity()?;
        }
        json::json_digest(&revision)
    }

    /// The target revision: the manifest view, every visible `files` and `lock_files` entry,
    /// the prepared artifacts and, when the view names the host, the host identity.
    pub(crate) fn target_revision(
        &self,
        workspace: &Path,
        prepared: &PreparedOutput,
    ) -> Result<String, String> {
        let mut bound = BTreeMap::new();
        hash_bindings(&mut bound, &self.files, None, "file.")?;
        hash_bindings(&mut bound, &self.locks, None, "lock.")?;
        let base = canonicalize(workspace)?;
        for key in prepared.artifacts.keys() {
            let path = resolve_prepared_artifact(&base, prepared, key)?;
            bound.insert(format!("prepared.{key}"), byte_digest(&path)?);
        }
        if let Some(key) = &prepared.target_artifact {
            let digest = bound
                .get(&format!("prepared.{key}"))
                .cloned()
                .ok_or_else(|| {
                    format!("prepare target_artifact {key:?} does not name a prepared artifact")
                })?;
            bound.insert("target-artifact".into(), digest);
        }
        if self.host.is_some() {
            bound.insert("host".into(), json::json_digest(&self.host_identity()?)?);
        }
        json::json_digest(
            &json!({"format":"point/0", "manifest":self.view_digest, "bound":bound, "artifact_paths":prepared.artifacts}),
        )
    }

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

    pub(crate) fn policy_for(&self, source: &str) -> Option<ToolPolicyDefaults> {
        let combo = self
            .accepted_sources
            .get(source)
            .and_then(|c| c.policy.as_ref());
        let merged = match (&self.target_policy, combo) {
            (None, None) => return None,
            (Some(t), None) => t.clone(),
            (None, Some(c)) => c.clone(),
            (Some(t), Some(c)) => t.merge_override(c),
        };
        (!merged.is_empty()).then_some(merged)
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

/// The digest of the manifest view: `json` with `targets` reduced to the `target` entry.
fn view_digest(mut json: Json, target: &str) -> Result<String, String> {
    let section = json
        .get_mut("targets")
        .and_then(Json::as_object_mut)
        .and_then(|targets| targets.remove(target))
        .ok_or_else(|| format!("target {target:?} is not declared"))?;
    json["targets"] = json!({ target: section });
    json::json_digest(&json)
}

fn require_empty(value: Option<&Json>, field: &str) -> Result<(), String> {
    if let Some(value) = value {
        let entries = value
            .as_object()
            .ok_or_else(|| format!("{field} must be an object"))?;
        if !entries.is_empty() {
            return Err(format!("{field} are not supported"));
        }
    }
    Ok(())
}

impl Driver {
    fn read(
        json: &Json,
        directory: &Path,
        files: &Bindings,
        locks: &Bindings,
    ) -> Result<Self, String> {
        let fields = json::fields(
            json,
            &["name", "version", "execution", "command", "files"],
            &["slots", "inputs"],
            true,
        )?;
        let name = json::text(&fields["name"], "driver name")?.to_owned();
        let execution = json::text(&fields["execution"], "driver execution")?.to_owned();
        if !is_name(&name) || crate::driver::protocol(&execution).is_none() {
            return Err("expected a named driver with batch or sequence execution".into());
        }
        let version = json::text(&fields["version"], "driver version")?.to_owned();
        let (mut bound, mut resolved) =
            component_files(&fields["files"], files, "driver", &fields["command"])?;
        let inputs = match fields.get("inputs") {
            None => Inputs::default(),
            Some(inputs) => read_inputs(inputs, files, locks, "driver")?,
        };
        for key in inputs.files {
            resolved.insert(key.clone(), json!(utf8_path(&files[&key], &key)?));
            bound.insert(key);
        }
        let mut resolved_locks = Map::new();
        for key in &inputs.lock_files {
            resolved_locks.insert(key.clone(), json!(utf8_path(&locks[key], key)?));
        }
        let command = Argv::read(
            &fields["command"],
            directory,
            &Scope {
                files: bound
                    .iter()
                    .map(|key| (key.as_str(), &files[key]))
                    .collect(),
                paths: Vec::new(),
                artifacts: Some(&inputs.artifacts),
            },
        )?;
        let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
        let slots_map = slots.as_object().ok_or("driver slots must be an object")?;
        let mut observations = BTreeSet::new();
        if let Some(supported) = slots_map.get("observations") {
            for item in json::list(supported, "declared observations")? {
                let item = json::text(item, "observation")?;
                if !ata_types::scenario::is_component_name(item) || !observations.insert(item) {
                    return Err(format!("invalid or repeated declared observation {item:?}"));
                }
            }
        }
        if let Some(codec) = slots_map.get("value_codec") {
            let binding = json::text(codec, "value_codec binding")?;
            if !bound.contains(binding) {
                return Err(format!(
                    "value_codec refers to unbound driver file {binding:?}"
                ));
            }
        }
        let mut env = BTreeMap::new();
        if let Some(vars) = fields.get("x-env") {
            for (key, value) in vars.as_object().ok_or("driver x-env must be an object")? {
                let value = value.as_str().ok_or("environment values must be strings")?;
                if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                    return Err(format!("invalid environment variable {key:?}"));
                }
                let key = if cfg!(windows) && key.eq_ignore_ascii_case("PATH") {
                    "PATH"
                } else {
                    key
                };
                if env.insert(key.to_owned(), value.into()).is_some() {
                    return Err(format!("duplicate environment variable {key:?}"));
                }
            }
        }
        // Use the process builder's Windows key equivalence, not a second case-folding rule.
        if cfg!(windows) && Command::new("").envs(&env).get_envs().count() != env.len() {
            return Err("driver x-env has duplicate case-insensitive names on Windows".into());
        }
        Ok(Self {
            name,
            version,
            execution,
            observations: observations.into_iter().map(str::to_owned).collect(),
            command,
            files: bound,
            locks: inputs.lock_files,
            artifacts: inputs.artifacts,
            slots,
            bindings: json!({"files": resolved, "lock_files": resolved_locks, "artifacts": {}}),
            env,
            config_digest: json::json_digest(json)?,
        })
    }

    fn search_path(&self) -> Cow<'_, OsStr> {
        self.env.get("PATH").map_or_else(
            || Cow::Owned(env::var_os("PATH").unwrap_or_default()),
            |path| Cow::Borrowed(OsStr::new(path)),
        )
    }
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
                if kind != "differential" && !json::is_extension_name(kind) {
                    return Err(format!(
                        "checker kind must be \"differential\" or an x- extension name, got {kind:?}"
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
            Some(inputs) => read_inputs(inputs, files, locks, "checker")?,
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

/// A component's declared `inputs` (tool protocol §2.2).
#[derive(Default)]
struct Inputs {
    files: BTreeSet<String>,
    lock_files: BTreeSet<String>,
    artifacts: BTreeSet<String>,
}

fn read_policy_defaults(value: &Json) -> Result<ToolPolicyDefaults, String> {
    let fields = json::fields(value, &[], &["hidden_count", "sealed", "copy_scan"], true)?;
    let hidden_count = match fields.get("hidden_count") {
        None => None,
        Some(v) => Some(
            safe_uint(v)
                .ok_or_else(|| "hidden_count must be a nonnegative safe integer".to_owned())?,
        ),
    };
    let sealed = match fields.get("sealed") {
        None => None,
        Some(v) => {
            let sfields = json::fields(v, &[], &["batch_size", "strict_batch_size"], true)
                .map_err(|err| format!("sealed: {err}"))?;
            let batch_size = match sfields.get("batch_size") {
                None => None,
                Some(n) => Some(safe_uint(n).ok_or_else(|| {
                    "sealed: batch_size must be a nonnegative safe integer".to_owned()
                })?),
            };
            let strict_batch_size = match sfields.get("strict_batch_size") {
                None => None,
                Some(n) => Some(safe_uint(n).ok_or_else(|| {
                    "sealed: strict_batch_size must be a nonnegative safe integer".to_owned()
                })?),
            };
            Some(ToolSealedDefaults {
                batch_size,
                strict_batch_size,
            })
        }
    };
    let copy_scan = match fields.get("copy_scan") {
        None => None,
        Some(v) => {
            let cfields = json::fields(v, &[], &["enabled", "ignore"], true)
                .map_err(|err| format!("copy_scan: {err}"))?;
            let enabled = match cfields.get("enabled") {
                None => None,
                Some(b) => Some(
                    b.as_bool()
                        .ok_or_else(|| "copy_scan: enabled must be a boolean".to_owned())?,
                ),
            };
            let ignore = match cfields.get("ignore") {
                None => None,
                Some(raw_ignore) => {
                    let items = raw_ignore.as_array().ok_or_else(|| {
                        "copy_scan: ignore must be an array of strings".to_owned()
                    })?;
                    let mut list = Vec::with_capacity(items.len());
                    let mut seen = BTreeSet::new();
                    for item in items {
                        let entry = item.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                            "copy_scan: ignore entries must be non-empty strings".to_owned()
                        })?;
                        if !seen.insert(entry) {
                            return Err(format!("copy_scan: duplicate ignore entry {entry:?}"));
                        }
                        list.push(entry.to_owned());
                    }
                    Some(list)
                }
            };
            Some(ToolCopyScanDefaults { enabled, ignore })
        }
    };
    Ok(ToolPolicyDefaults {
        hidden_count,
        sealed,
        copy_scan,
    })
}

fn read_may_differ(value: &Json) -> Result<Vec<Rule>, String> {
    let entries = value
        .as_object()
        .ok_or("may_differ must be an object mapping rule ids to paths")?;
    let mut rules = Vec::with_capacity(entries.len());
    for (id, raw_path) in entries {
        if !is_name(id) {
            return Err(format!("invalid may_differ rule id {id:?}"));
        }
        let path_str = raw_path
            .as_str()
            .ok_or_else(|| format!("may_differ.{id}: path must be a string"))?;
        let path =
            ContractPath::parse(path_str).map_err(|err| format!("may_differ.{id}: {err}"))?;
        if path.segments.is_empty() {
            return Err(format!(
                "may_differ.{id}: may-differ cannot select a whole point root"
            ));
        }
        rules.push(Rule::may_differ(id, path));
    }
    Ok(rules)
}

fn read_checkers(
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

fn read_inputs(
    inputs: &Json,
    files: &Bindings,
    locks: &Bindings,
    component: &str,
) -> Result<Inputs, String> {
    let fields = json::fields(inputs, &[], &["files", "lock_files", "artifacts"], true)?;
    let names = |member: &str, what: &str, known: Option<&Bindings>| match fields.get(member) {
        None => Ok(BTreeSet::new()),
        Some(list) => input_names(list, &format!("{component} input {what} binding"), known),
    };
    Ok(Inputs {
        files: names("files", "file", Some(files))?,
        lock_files: names("lock_files", "lock_file", Some(locks))?,
        artifacts: names("artifacts", "artifact", None)?,
    })
}

fn input_names(
    list: &Json,
    what: &str,
    known: Option<&Bindings>,
) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for item in json::list(list, what)? {
        let key = json::text(item, what)?;
        if !is_name(key) {
            return Err(format!("invalid {what} name {key:?}"));
        }
        if let Some(known) = known
            && !known.contains_key(key)
        {
            return Err(format!("unknown {what} {key:?}"));
        }
        if !names.insert(key.to_owned()) {
            return Err(format!("duplicate {what} {key:?}"));
        }
    }
    Ok(names)
}

fn resolve_prepared_artifact(
    base: &Path,
    prepared: &PreparedOutput,
    key: &str,
) -> Result<PathBuf, String> {
    let relative = prepared
        .artifacts
        .get(key)
        .ok_or_else(|| format!("missing prepared artifact {key:?}"))?;
    let path = canonicalize(&base.join(relative))?;
    if !path.starts_with(base) {
        return Err(format!(
            "prepared artifact {key:?} escapes the workspace: {}",
            relative.display()
        ));
    }
    Ok(path)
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

fn utf8_path<'a>(path: &'a Path, key: &str) -> Result<&'a str, String> {
    path.to_str()
        .ok_or_else(|| format!("binding {key:?} path must be UTF-8"))
}

/// A component's file binding keys and their resolved absolute paths (`bindings.files`). Only
/// a host command (tool protocol §2.4) may bind no file: the host identity takes their place.
fn component_files(
    list: &Json,
    files: &Bindings,
    what: &str,
    command: &Json,
) -> Result<(BTreeSet<String>, Map<String, Json>), String> {
    let mut bound = BTreeSet::new();
    let mut resolved = Map::new();
    for item in json::list(list, &format!("{what} files"))? {
        let key = json::text(item, &format!("{what} file binding"))?;
        let path = files
            .get(key)
            .ok_or_else(|| format!("unknown {what} file binding {key:?}"))?;
        if !bound.insert(key.to_owned()) {
            return Err(format!("duplicate {what} file binding {key:?}"));
        }
        let path = path
            .to_str()
            .ok_or_else(|| format!("{what} file binding {key:?} path must be UTF-8"))?;
        resolved.insert(key.to_owned(), json!(path));
    }
    if bound.is_empty() && !host_command::named_by(command) {
        return Err(format!("{what} files must not be empty"));
    }
    Ok((bound, resolved))
}

/// Decode a one-object command reply: the `ok` payload, or the command's `error`.
pub(crate) fn reply(operation: &str, output: &[u8]) -> Result<Json, String> {
    let mut reply =
        json::parse(output).map_err(|err| format!("invalid {operation} reply: {err}"))?;
    let members = json::fields(&reply, &[], &["ok", "error"], true)?;
    json::validate_extensions(members)?;
    match (members.contains_key("ok"), members.get("error")) {
        (true, None) => Ok(reply["ok"].take()),
        (false, Some(error)) => {
            let error = json::fields(error, &["code", "message"], &[], true)?;
            validate_plain(&members["error"])?;
            let code = json::text(&error["code"], "operation error code")?;
            if !is_name(code) {
                return Err(format!("invalid {operation} error code {code:?}"));
            }
            let msg = json::text(&error["message"], "operation error message")?;
            Err(format!("{operation}: {code}: {msg}"))
        }
        _ => Err(format!(
            "{operation} reply must contain exactly one of ok or error"
        )),
    }
}

fn bindings(
    value: &Json,
    directory: Option<&Path>,
    rel_paths: Option<&mut BTreeSet<String>>,
) -> Result<Bindings, String> {
    let mut rel_paths = rel_paths;
    value
        .as_object()
        .ok_or("file bindings must be an object")?
        .iter()
        .map(|(name, value)| {
            if !is_name(name) {
                return Err(format!("invalid file binding name {name:?}"));
            }
            let text = json::text(value, name)?;
            let path = match directory {
                Some(directory) => json::manifest_path(directory, text),
                None => json::reply_path(text),
            }?;
            if let Some(set) = rel_paths.as_deref_mut() {
                set.insert(text.to_owned());
            }
            Ok((name.clone(), path))
        })
        .collect()
}

/// Parse an operation entry; `append` admits the context-only `refine` with `append`.
fn operation_entry(
    value: &Json,
    append: bool,
    directory: &Path,
    files: &Bindings,
    locks: &Bindings,
) -> Result<Operation, String> {
    let optional: &[&str] = if append {
        &["command", "base", "append", "slots"]
    } else {
        &["command", "base", "slots"]
    };
    let fields = json::fields(value, &["mode"], optional, true)?;
    let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
    if !slots.is_object() {
        return Err("operation slots must be an object".into());
    }
    let bound = || files.values().chain(locks.values());
    let scope = Scope {
        files: files
            .iter()
            .map(|(key, path)| (key.as_str(), path))
            .collect(),
        paths: locks.values().collect(),
        artifacts: None,
    };
    let command = |value| Argv::read(value, directory, &scope);
    let mode = match (
        fields["mode"].as_str(),
        fields.get("base"),
        fields.get("command"),
        fields.get("append"),
    ) {
        (Some("default" | "own"), None, Some(argv), None) => Mode::Command(command(argv)?),
        (Some("refine"), Some(base), Some(argv), None) => Mode::Refine {
            base: command(base)?,
            command: command(argv)?,
        },
        (Some("refine"), Some(base), None, Some(append)) => {
            let append = json::text(append, "append file")?;
            let path = json::manifest_path(directory, append)?;
            if !bound().any(|bound_path| *bound_path == path) {
                return Err(format!("append file {append:?} has no file binding"));
            }
            Mode::Append {
                base: command(base)?,
                path,
            }
        }
        _ if append => return Err("expected own/default with command, or refine with base and exactly one of command or append".into()),
        _ => return Err("expected own/default with command, or refine with base and command".into()),
    };
    Ok(Operation { mode, slots })
}

fn operation_request(operation: &str, session: &Json, unit: Option<&str>) -> Json {
    let mut request = json!({"operation":operation,"session":session});
    if let Some(unit) = unit {
        request["unit"] = json!(unit);
    }
    request
}

/// Validate a `prepare` payload: workspace-relative artifacts, possibly none (an interpreted
/// target executed in place), and an optional `target_artifact`.
fn prepared_output(reply: &Json) -> Result<PreparedOutput, String> {
    let result = json::fields(reply, &["artifacts"], &["target_artifact"], true)?;
    let artifacts = bindings(&result["artifacts"], None, None)?;
    let target_artifact = match result.get("target_artifact") {
        None => None,
        Some(value) => {
            let key = json::text(value, "prepare target_artifact")?;
            if !is_name(key) {
                return Err(format!("invalid prepare target_artifact name {key:?}"));
            }
            if !artifacts.contains_key(key) {
                return Err(format!(
                    "prepare target_artifact {key:?} does not name a prepared artifact"
                ));
            }
            Some(key.to_owned())
        }
    };
    Ok(PreparedOutput {
        artifacts,
        target_artifact,
    })
}

fn read_append(path: &Path) -> Result<Json, String> {
    if !path.is_file() {
        return Err(format!(
            "append file {} is missing or not a regular file",
            path.display()
        ));
    }
    let read_error = |err| format!("reading append file {}: {err}", path.display());
    let limit = contribution::MAX_CONTEXT_BYTES;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(read_error)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() > limit {
        return Err(format!("append file exceeds {limit} bytes"));
    }
    let body = Json::String(
        String::from_utf8(bytes).map_err(|err| format!("append file must be UTF-8: {err}"))?,
    );
    if canonical_json(&body)?.len() + r#"{"text":[]}"#.len() > limit {
        return Err(format!(
            "canonical append contribution exceeds {limit} bytes"
        ));
    }
    Ok(body)
}

fn canonicalize(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|err| format!("{}: {err}", path.display()))
}

fn byte_digest(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!(
            "bound file {} is missing or not a regular file",
            path.display()
        ));
    }
    json::read(path).map(digest)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    false
}

fn hash_bindings(
    bound: &mut BTreeMap<String, String>,
    files: &Bindings,
    root: Option<&Path>,
    prefix: &str,
) -> Result<(), String> {
    for (key, path) in files {
        let digest = match root {
            Some(root) => byte_digest(&root.join(path)),
            None => byte_digest(path),
        }?;
        bound.insert(format!("{prefix}{key}"), digest);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
