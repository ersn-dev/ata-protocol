//! The manifest: reads and validates `ata-manifest.json`, resolves bindings and drivers, and
//! computes the revisions and evidence identities that bind a manifest to a session.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

use ata_types::{
    contract::{CompareSettings, Path as ContractPath, Rule},
    json::{
        serde_json::{Map, Value as Json, json},
        validate_plain,
    },
    policy::{ToolCopyScanDefaults, ToolPolicyDefaults, ToolSealedDefaults},
    scenario::is_name,
    value::safe_uint,
};

use crate::{
    checker::{Checker, read_checkers},
    folder::{ProjectFile, overlap, slash_path},
    json::{self, Argv, Scope},
    operation::{Operation, operation_entry},
    prerequisite::{Checked, Pins, Prerequisites},
    process,
};

const SCHEMA: &str = "urn:ata-protocol:schema:manifest:0";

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
    /// What the author of the manifest tells the agent.
    pub(crate) note: Option<String>,
    /// The manifest as it was read.
    pub(crate) json: Json,
    /// All declared sources mapped to their original-side drivers.
    pub(crate) sources: BTreeMap<String, Driver>,
    /// Each declared source's `required_commands`.
    pub(crate) source_prerequisites: BTreeMap<String, Prerequisites>,
    /// The resolved target's `required_commands`.
    pub(crate) target_prerequisites: Prerequisites,
    /// The resolved session target name.
    pub(crate) target_name: String,
    /// Target-level policy defaults declared under `targets.<R>.policy`.
    pub(crate) target_policy: Option<ToolPolicyDefaults>,
    /// Sources accepted by the resolved target, mapped to optional tool-level combination defaults.
    pub(crate) accepted_sources: BTreeMap<String, SourceCombination>,
    pub(crate) path: PathBuf,
    pub(crate) directory: PathBuf,
    /// Digest of the manifest view: the canonical manifest with `targets` reduced to the
    /// resolved target's section (tool protocol §5.3).
    pub(crate) view_digest: String,
    pub(crate) discover: Operation,
    pub(crate) prepare: Operation,
    pub(crate) target: Driver,
    pub(crate) checkers: BTreeMap<String, Checker>,
    /// The visible `files`: the top level plus the resolved target section's.
    pub(crate) files: Bindings,
    /// The visible `lock_files`: the top level plus the resolved target section's.
    pub(crate) locks: Bindings,
    /// Manifest-relative portable paths of all files bound by this manifest view (for snapshotting).
    pub(crate) bound_rel_paths: BTreeSet<String>,
    /// Project-relative paths of the original files and folders.
    pub(crate) originals: Bindings,
    /// Project-relative paths of the files and folders that both sides receive.
    pub(crate) shared: Bindings,
    /// Names left out of every bound folder, sorted.
    pub(crate) ignored_names: Vec<String>,
    pub(crate) pools: BTreeMap<String, PoolEntry>,
    /// The host executable, resolved only when some command names the host (`ata`).
    pub(crate) host: Option<PathBuf>,
}

pub(crate) struct Driver {
    pub(crate) name: String,
    pub(crate) version: String,
    /// `batch` or `sequence`: read only by the runner, never by the kernel.
    pub(crate) execution: String,
    /// Observation components declared in the `observations` slot.
    pub(crate) observations: Vec<String>,
    pub(crate) command: Argv,
    /// Implementation and input `files` keys; their bytes bind the side's revision.
    pub(crate) files: BTreeSet<String>,
    /// Input `lock_files` keys; on the original side their bytes bind the original revision.
    pub(crate) locks: BTreeSet<String>,
    /// Input prepared `artifacts` keys, resolved after `prepare` (target side only).
    pub(crate) artifacts: BTreeSet<String>,
    /// Input `original_files` keys (source drivers only).
    pub(crate) originals: BTreeSet<String>,
    /// Input `shared_files` keys.
    pub(crate) shared: BTreeSet<String>,
    pub(crate) slots: Json,
    /// `initialize` bindings: resolved `files` and `lock_files`. What lies in the project or
    /// the workspace is added at launch.
    pub(crate) bindings: Json,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) config_digest: String,
}

pub(crate) type Bindings = BTreeMap<String, PathBuf>;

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
            &[
                "lock_files",
                "original_files",
                "shared_files",
                "ignored_names",
                "note",
            ],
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
        let directory = path
            .parent()
            .ok_or("manifest needs a parent directory")?
            .to_owned();
        let mut bound_rel_paths = BTreeSet::new();
        let mut tool_file = |path: &str| {
            let resolved = json::manifest_path(&directory, path)?;
            bound_rel_paths.insert(path.to_owned());
            Ok(resolved)
        };
        let files = bindings(&fields["files"], &mut tool_file)?;
        let project_files = |member: &str| {
            fields
                .get(member)
                .map_or_else(
                    || Ok(Bindings::new()),
                    |value| bindings(value, json::reply_path),
                )
                .map_err(|err| format!("{member}: {err}"))
        };
        let originals = project_files("original_files")?;
        let shared = project_files("shared_files")?;
        for ((key, path), (other, original)) in pairs(&shared, &originals) {
            if overlap(path, original) {
                return Err(overlapping(key, path, other, original));
            }
        }
        let ignored_names = match fields.get("ignored_names") {
            None => Vec::new(),
            Some(names) => read_ignored_names(names)?,
        };
        let locks = fields
            .get("lock_files")
            .map(|value| bindings(value, &mut tool_file))
            .transpose()?
            .unwrap_or_default();
        if fields["operations"].get("context").is_some() {
            return Err("the operation `context` no longer exists: remove it, and write what the agent should know into the manifest's `note`".into());
        }
        let operations = json::fields(&fields["operations"], &["discover"], &[], false)?;
        let discover = operation_entry(&operations["discover"], &directory, &files, &locks)
            .map_err(|err| format!("discover operation: {err}"))?;

        let raw_sources = fields["sources"]
            .as_object()
            .ok_or("sources must be an object")?;
        if raw_sources.is_empty() {
            return Err("sources must declare at least one source".into());
        }
        let mut sources = BTreeMap::new();
        let mut source_prerequisites = BTreeMap::new();
        for (source_name, source_value) in raw_sources {
            if !is_name(source_name) {
                return Err(format!("invalid source name {source_name:?}"));
            }
            let source_fields =
                json::fields(source_value, &["driver"], &["required_commands"], true)
                    .map_err(|err| format!("source {source_name:?}: {err}"))?;
            let prerequisites = Prerequisites::read(source_fields.get("required_commands"))
                .map_err(|err| format!("source {source_name:?}: {err}"))?;
            source_prerequisites.insert(source_name.clone(), prerequisites);
            let visible = Visible {
                files: &files,
                locks: &locks,
                originals: Some(&originals),
                shared: Some(&shared),
            };
            let driver = Driver::read(&source_fields["driver"], &directory, &visible)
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
            &[
                "checkers",
                "files",
                "lock_files",
                "sources",
                "policy",
                "required_commands",
            ],
            true,
        )
        .map_err(|err| format!("target {target_name:?}: {err}"))?;
        let in_target = |err: String| format!("target {target_name:?}: {err}");
        let target_prerequisites =
            Prerequisites::read(section.get("required_commands")).map_err(in_target)?;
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
            for (key, path) in bindings(value, &mut tool_file).map_err(in_target)? {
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
            &directory,
            &visible_files,
            &visible_locks,
        )
        .map_err(|err| in_target(format!("prepare operation: {err}")))?;
        let target = Driver::read(
            &section["driver"],
            &directory,
            &Visible {
                files: &visible_files,
                locks: &visible_locks,
                originals: None,
                shared: Some(&shared),
            },
        )
        .map_err(|err| in_target(format!("driver: {err}")))?;
        let checkers = section
            .get("checkers")
            .map(|entries| read_checkers(entries, &directory, &visible_files, &visible_locks))
            .transpose()
            .map_err(in_target)?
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
        let names_host = [&discover, &prepare].into_iter().any(Operation::names_host)
            || sources
                .values()
                .chain(std::iter::once(&target))
                .any(|driver| driver.command.names_host())
            || checkers
                .values()
                .any(|checker| checker.command.names_host());
        let host = names_host.then(process::executable).transpose()?;
        let version = json::text(&fields["version"], "version")?.to_owned();
        let name = manifest_name.to_owned();
        let note = fields
            .get("note")
            .map(|note| {
                note.as_str()
                    .filter(|note| note.chars().count() <= 1000)
                    .map(str::to_owned)
                    .ok_or("note must be a string of at most 1000 characters")
            })
            .transpose()?;
        Ok(Self {
            name,
            version,
            note,
            sources,
            source_prerequisites,
            target_prerequisites,
            view_digest: view_digest(json.clone(), &target_name)?,
            target_name,
            target_policy,
            accepted_sources,
            path,
            directory,
            discover,
            prepare,
            target,
            checkers,
            files: visible_files,
            locks: visible_locks,
            bound_rel_paths,
            originals,
            shared,
            ignored_names,
            pools,
            host,
            json,
        })
    }

    /// The host identity `{version, digest}`; only a manifest naming the host has one.
    pub(crate) fn host_identity(&self) -> Result<Json, String> {
        process::identity(
            self.host
                .as_deref()
                .ok_or("the manifest names no host command")?,
        )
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

    /// Run `source`'s prerequisite checks on its driver's search path and environment.
    pub(crate) fn check_source(&self, source: &str) -> Result<Checked, String> {
        let driver = self.source_driver(source)?;
        self.source_prerequisites[source].check(
            &format!("source {source:?}"),
            &self.directory,
            &driver.search_path(),
            &driver.env,
        )
    }

    /// Run the resolved target's prerequisite checks on its driver's search path and
    /// environment.
    pub(crate) fn check_target(&self) -> Result<Checked, String> {
        self.target_prerequisites.check(
            &format!("target {:?}", self.target_name),
            &self.directory,
            &self.target.search_path(),
            &self.target.env,
        )
    }

    /// The driver's process; `bindings` are its resolved `initialize` bindings, whose
    /// `artifacts` a command referencing a prepared artifact launches or passes, and `pins`
    /// its side's checked prerequisites. Its stderr stays piped: a driver can write its inputs
    /// there, hidden ones too, so whoever runs it keeps it out of sight.
    pub(crate) fn command(
        &self,
        driver: &Driver,
        bindings: &Json,
        pins: &Pins,
    ) -> Result<Command, String> {
        let mut command = driver.command.command(
            &self.directory,
            &driver.search_path(),
            self.host.as_deref(),
            bindings["artifacts"].as_object(),
            pins,
        )?;
        command.envs(&driver.env);
        Ok(command)
    }

    /// The driver's `initialize` bindings, with its project files resolved in `root` and its
    /// input artifacts in the workspace. Only the target side has prepared artifacts; the
    /// original driver cannot declare any.
    pub(crate) fn driver_bindings(
        &self,
        driver: &Driver,
        root: &Path,
        prepared: Option<(&Path, &PreparedOutput)>,
    ) -> Result<Json, String> {
        let mut bindings = driver.bindings.clone();
        let mut folders = false;
        for (member, keys, paths) in [
            ("original_files", &driver.originals, &self.originals),
            ("shared_files", &driver.shared, &self.shared),
        ] {
            for key in keys {
                let file = ProjectFile::find(root, &paths[key])
                    .map_err(|err| format!("{member} {key:?}: {err}"))?;
                bindings[member][key] = json!(utf8_path(&file.path, key)?);
                folders = true;
            }
        }
        if !driver.artifacts.is_empty() {
            let (workspace, prepared) =
                prepared.ok_or("driver input artifacts need a prepared target")?;
            for key in &driver.artifacts {
                let artifact = prepared_artifact(root, workspace, prepared, key)?;
                bindings["artifacts"][key] = json!(utf8_path(&artifact.path, key)?);
                folders |= artifact.is_folder;
            }
        }
        if folders || !self.ignored_names.is_empty() {
            bindings["ignored_names"] = json!(self.ignored_names);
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
}

/// The digest of the manifest view: `json` with `targets` reduced to the `target` entry.
pub(crate) fn view_digest(mut json: Json, target: &str) -> Result<String, String> {
    let section = json
        .get_mut("targets")
        .and_then(Json::as_object_mut)
        .and_then(|targets| targets.remove(target))
        .ok_or_else(|| format!("target {target:?} is not declared"))?;
    json["targets"] = json!({ target: section });
    json::json_digest(&json)
}

/// The bindings that a component entry may name. A side that must not receive some project
/// files has `None` for them.
pub(crate) struct Visible<'a> {
    pub(crate) files: &'a Bindings,
    pub(crate) locks: &'a Bindings,
    pub(crate) originals: Option<&'a Bindings>,
    pub(crate) shared: Option<&'a Bindings>,
}

impl Driver {
    fn read(json: &Json, directory: &Path, visible: &Visible<'_>) -> Result<Self, String> {
        let (files, locks) = (visible.files, visible.locks);
        let fields = json::fields(
            json,
            &["name", "version", "execution", "command", "files"],
            &["slots", "inputs", "env"],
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
            Some(inputs) => read_inputs(inputs, visible, "driver")?,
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
        if let Some(vars) = fields.get("env") {
            // Names that differ only in ASCII case are one variable on Windows; refusing them
            // everywhere keeps one manifest valid on every platform.
            let mut folded = BTreeSet::new();
            for (key, value) in vars.as_object().ok_or("driver env must be an object")? {
                let value = value.as_str().ok_or("driver env values must be strings")?;
                if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                    return Err(format!("invalid driver env variable {key:?}"));
                }
                if process::STRIPPED_ENV
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                {
                    return Err(format!(
                        "driver env cannot set {key:?}, which the host removes from every child"
                    ));
                }
                if !folded.insert(key.to_ascii_uppercase()) {
                    return Err(format!(
                        "driver env has duplicate case-insensitive name {key:?}"
                    ));
                }
                let key = if cfg!(windows) && key.eq_ignore_ascii_case("PATH") {
                    "PATH"
                } else {
                    key
                };
                env.insert(key.to_owned(), value.to_owned());
            }
        }
        // Beyond ASCII, use the process builder's Windows key equivalence, not a second
        // case-folding rule.
        if cfg!(windows) && Command::new("").envs(&env).get_envs().count() != env.len() {
            return Err("driver env has duplicate case-insensitive names on Windows".into());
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
            originals: inputs.originals,
            shared: inputs.shared,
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

/// A component's declared `inputs` (tool protocol §2.2).
#[derive(Default)]
pub(crate) struct Inputs {
    pub(crate) files: BTreeSet<String>,
    pub(crate) lock_files: BTreeSet<String>,
    pub(crate) artifacts: BTreeSet<String>,
    pub(crate) originals: BTreeSet<String>,
    pub(crate) shared: BTreeSet<String>,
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

pub(crate) fn read_inputs(
    inputs: &Json,
    visible: &Visible<'_>,
    component: &str,
) -> Result<Inputs, String> {
    let optional = [
        "files",
        "lock_files",
        "artifacts",
        "original_files",
        "shared_files",
    ];
    let fields = json::fields(inputs, &[], &optional, true)?;
    for (member, visible, receivers) in [
        ("original_files", visible.originals, "a source driver"),
        ("shared_files", visible.shared, "a driver"),
    ] {
        if visible.is_none() && fields.contains_key(member) {
            return Err(format!("only {receivers} can have {member} as inputs"));
        }
    }
    let names = |member: &str, what: &str, known: Option<&Bindings>| match fields.get(member) {
        None => Ok(BTreeSet::new()),
        Some(list) => input_names(list, &format!("{component} input {what} binding"), known),
    };
    Ok(Inputs {
        files: names("files", "file", Some(visible.files))?,
        lock_files: names("lock_files", "lock_file", Some(visible.locks))?,
        artifacts: names("artifacts", "artifact", None)?,
        originals: names("original_files", "original_file", visible.originals)?,
        shared: names("shared_files", "shared_file", visible.shared)?,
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

/// `ignored_names`: distinct names of files or folders, not paths.
fn read_ignored_names(names: &Json) -> Result<Vec<String>, String> {
    let mut read = BTreeSet::new();
    for name in json::list(names, "ignored_names")? {
        let name = json::text(name, "ignored_names entry")?;
        if name.contains(['/', '\\', ':', '\0']) || matches!(name, "." | "..") {
            return Err(format!(
                "ignored_names entry {name:?} must be the name of a file or folder, not a path"
            ));
        }
        if !read.insert(name.to_owned()) {
            return Err(format!("duplicate ignored_names entry {name:?}"));
        }
    }
    Ok(read.into_iter().collect())
}

/// Every pair of an entry of `one` and an entry of `other`.
pub(crate) fn pairs<'a, P>(
    one: &'a BTreeMap<String, P>,
    other: &'a BTreeMap<String, P>,
) -> impl Iterator<Item = ((&'a String, &'a P), (&'a String, &'a P))> {
    one.iter()
        .flat_map(move |entry| other.iter().map(move |other| (entry, other)))
}

pub(crate) fn overlapping(key: &str, path: &Path, other: &str, original: &Path) -> String {
    format!(
        "shared_files {key:?} ({}) overlaps original_files {other:?} ({}): the target would receive original files",
        slash_path(path),
        slash_path(original),
    )
}

/// The artifact `key` in the workspace of the project at `root`.
pub(crate) fn prepared_artifact(
    root: &Path,
    workspace: &Path,
    prepared: &PreparedOutput,
    key: &str,
) -> Result<ProjectFile, String> {
    let relative = prepared
        .artifacts
        .get(key)
        .ok_or_else(|| format!("missing prepared artifact {key:?}"))?;
    let workspace = canonicalize(workspace)?;
    let artifact = ProjectFile::find(root, &workspace.join(relative))
        .map_err(|err| format!("prepared artifact {key:?}: {err}"))?;
    if !artifact.path.starts_with(&workspace) {
        return Err(format!(
            "prepared artifact {key:?} escapes the workspace: {}",
            relative.display()
        ));
    }
    Ok(artifact)
}

pub(crate) fn canonical_scenario_ids(scenario_ids: &[String]) -> Result<Vec<String>, String> {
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

pub(crate) fn utf8_path<'a>(path: &'a Path, key: &str) -> Result<&'a str, String> {
    path.to_str()
        .ok_or_else(|| format!("binding {key:?} path must be UTF-8"))
}

/// A component's file binding keys and their resolved absolute paths (`bindings.files`). Only
/// a host command (tool protocol §2.4) may bind no file: the host identity takes their place.
pub(crate) fn component_files(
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
    if bound.is_empty() && !process::named_by(command) {
        return Err(format!("{what} files must not be empty"));
    }
    Ok((bound, resolved))
}

/// A map from binding names to paths, each read by `resolve`.
pub(crate) fn bindings(
    value: &Json,
    mut resolve: impl FnMut(&str) -> Result<PathBuf, String>,
) -> Result<Bindings, String> {
    value
        .as_object()
        .ok_or("file bindings must be an object")?
        .iter()
        .map(|(name, value)| {
            if !is_name(name) {
                return Err(format!("invalid file binding name {name:?}"));
            }
            Ok((name.clone(), resolve(json::text(value, name)?)?))
        })
        .collect()
}

pub(crate) fn canonicalize(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|err| format!("{}: {err}", path.display()))
}

#[cfg(test)]
pub(crate) mod tests {
    use ata_types::{
        json::serde_json::{Value, json},
        scenario::Scenario,
    };

    use crate::{MANIFEST_FILE, Tool, json};

    /// The `inc` fixture manifest in a fresh directory with stub bytes for every bound file.
    pub(crate) fn inc_fixture(
        edit: impl FnOnce(&mut Value),
    ) -> (tempfile::TempDir, Result<Tool, String>) {
        inc_fixture_for(None, edit)
    }

    /// [`inc_fixture`] loaded for `target`.
    pub(crate) fn inc_fixture_for(
        target: Option<&str>,
        edit: impl FnOnce(&mut Value),
    ) -> (tempfile::TempDir, Result<Tool, String>) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for file in [
            "driver.py",
            "codecs/default.py",
            "pool.jsonl",
            "deps.lock",
            "src/subject.py",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file).unwrap();
        }
        let mut manifest = json::parse(ata_testkit::INC_MANIFEST_JSON.as_bytes()).unwrap();
        manifest["lock_files"] = json!({"deps": "deps.lock"});
        edit(&mut manifest);
        let path = root.join(MANIFEST_FILE);
        std::fs::write(&path, manifest.to_string()).unwrap();
        let tool = Tool::load(path, "inc-fixture".into(), target).map_err(|err| err.message);
        (temp, tool)
    }

    #[test]
    fn omitted_observations_do_not_grant_capabilities_advertised_by_the_driver() {
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.join(MANIFEST_FILE);
        fs::write(
            root.join("subject.py"),
            "def inc(n):\n    print(n)\n    return n + 1\n",
        )
        .unwrap();
        let mut manifest = json::parse(ata_testkit::INC_MANIFEST_JSON.as_bytes()).unwrap();
        ata_testkit::install_python_driver(root);
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}],
            "points": {"after-call": {"after_step": 0, "components": ["stdout"]}},
        }))
        .unwrap();
        let run = |manifest: &Tool| {
            crate::execute(
                &manifest.0,
                &manifest.0.target,
                manifest
                    .0
                    .driver_bindings(&manifest.0.target, root, None)
                    .unwrap(),
                "target",
                root,
                std::slice::from_ref(&scenario),
                &Default::default(),
            )
        };
        fs::write(&path, manifest.to_string()).unwrap();
        let tool = Tool::load(path.clone(), "inc-fixture".into(), None).unwrap();
        let reply = run(&tool).unwrap();
        assert_eq!(
            reply.observations[0].observation.to_json(),
            json!({"stdout":{"$bytes":"MQo="}})
        );

        manifest["targets"]["target"]["driver"]["slots"]
            .as_object_mut()
            .unwrap()
            .remove("observations");
        fs::write(&path, manifest.to_string()).unwrap();
        let tool = Tool::load(path, "inc-fixture".into(), None).unwrap();
        assert!(tool.0.target.observations.is_empty());
        let err = run(&tool).unwrap_err();
        assert!(
            err.contains("target driver does not declare observation \"stdout\""),
            "{err}"
        );
    }

    #[test]
    fn target_entries_see_section_bindings_and_top_level_entries_do_not() {
        let section_file = |manifest: &mut Value| {
            manifest["targets"]["target"]["files"] = json!({"own": "src/subject.py"});
        };
        let (_temp, tool) = inc_fixture(|manifest| {
            section_file(manifest);
            let target = &mut manifest["targets"]["target"];
            target["driver"]["files"] = json!(["driver", "codec", "own"]);
            target["prepare"]["command"] = json!(["python3", {"file": "own"}]);
        });
        let tool = tool.unwrap();
        assert!(tool.0.files.contains_key("own"));
        assert!(tool.0.target.files.contains("own"));

        for (pointer, value) in [
            ("/sources/original/driver/files", json!(["driver", "own"])),
            (
                "/operations/discover/command",
                json!(["python3", {"file": "own"}]),
            ),
            ("/scenario_pools/inc", json!("own")),
        ] {
            let (_temp, tool) = inc_fixture(|manifest| {
                section_file(manifest);
                *manifest.pointer_mut(pointer).unwrap() = value;
            });
            assert!(tool.is_err(), "{pointer} resolved a section binding");
        }
    }

    #[test]
    fn driver_bindings_resolve_only_the_driver_files() {
        let prototype = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "textkit-pyo3",
            "version": "0.1.0",
            "operations": {
                "discover": {"mode": "own", "command": ["python3", "discover.py"]}
            },
            "sources": {
                "python": {
                    "driver": {
                        "name": "python-function",
                        "version": "0.1.0",
                        "execution": "batch",
                        "command": ["python3", {"file": "python-function"}],
                        "files": ["python-function", "default-codec", "rust-anything-codec"],
                        "slots": {
                            "module": "textkit.words",
                            "import_root": "src",
                            "value_codec": "rust-anything-codec",
                            "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
                        },
                        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
                    },
                    "required_commands": {
                        "python": {"check": ["python3", "--version"], "version": ">=3.11"}
                    }
                }
            },
            "targets": {
                "rust-pyo3": {
                    "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
                    "driver": {
                        "name": "python-function",
                        "version": "0.1.0",
                        "execution": "batch",
                        "command": ["python3", {"file": "python-function"}],
                        "files": ["python-function", "default-codec", "rust-anything-codec"],
                        "slots": {
                            "module": "textkit_rs",
                            "import_root": "python",
                            "value_codec": "rust-anything-codec",
                            "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
                        },
                        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
                    },
                    "files": {"prepare": "prepare.py"},
                    "required_commands": {
                        "python": {"check": ["python3", "--version"], "version": ">=3.11"}
                    }
                }
            },
            "files": {
                "discover": "discover.py",
                "python-function": "vendor/python-function/driver.py",
                "default-codec": "vendor/python-function/codecs/default.py",
                "rust-anything-codec": "vendor/python-function/codecs/rust_anything.py",
                "textkit-pool": "pools/textkit.jsonl"
            },
            "original_files": {"textkit-words": "src/textkit/words.py"},
            "scenario_pools": {"textkit": "textkit-pool"}
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(MANIFEST_FILE);
        std::fs::write(&path, prototype.to_string()).unwrap();
        let tool = Tool::load(path.clone(), "textkit-pyo3".into(), None).unwrap();
        let driver = tool.0.source_driver("python").unwrap();
        assert_eq!(driver.slots["value_codec"], "rust-anything-codec");
        let files = driver.bindings["files"].as_object().unwrap();
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["default-codec", "python-function", "rust-anything-codec"]
        );
        assert_eq!(
            files["rust-anything-codec"],
            json!(
                temp.path()
                    .join("vendor/python-function/codecs/rust_anything.py")
            )
        );
        assert_eq!(driver.bindings["lock_files"], json!({}));
        assert_eq!(driver.bindings["artifacts"], json!({}));

        let mut manifest = prototype;
        manifest["targets"]["rust-pyo3"]["driver"]["slots"]["value_codec"] = json!("textkit-pool");
        std::fs::write(&path, manifest.to_string()).unwrap();
        let Err(error) = Tool::load(path, "textkit-pyo3".into(), None) else {
            panic!("value_codec naming a file outside the driver files was accepted");
        };
        assert!(
            error
                .message
                .contains("value_codec refers to unbound driver file"),
            "{}",
            error.message
        );
    }

    #[test]
    fn manifest_and_prepare_paths_reject_nonportable_spellings() {
        use super::bindings;

        let temp = tempfile::tempdir().unwrap();
        let manifest = temp.path().join("tool");
        let tool_file = |path: &str| json::manifest_path(&manifest, path);
        for path in [
            "", "/file", "./file", "a//file", "a/./file", "a/", r"a\file", "C:file", "a/\0",
        ] {
            let input = json!({"file": path});
            assert!(bindings(&input, tool_file).is_err(), "{path:?}");
            assert!(bindings(&input, json::reply_path).is_err(), "{path:?}");
        }
        let input = json!({"file": "unused/../../file"});
        assert_eq!(
            bindings(&input, tool_file).unwrap()["file"],
            temp.path().join("file")
        );
        assert!(bindings(&input, json::reply_path).is_err());
    }

    #[test]
    fn driver_inputs_are_passed_and_bound_and_slots_default_to_empty() {
        use super::PreparedOutput;

        let (temp, tool) = inc_fixture(|manifest| {
            let original = &mut manifest["sources"]["original"]["driver"];
            original.as_object_mut().unwrap().remove("slots");
            original["inputs"] = json!({"files": ["pool"]});
            manifest["targets"]["target"]["driver"]["inputs"] =
                json!({"lock_files": ["deps"], "artifacts": ["lib"]});
        });
        let tool = tool.unwrap();
        let root = temp.path().canonicalize().unwrap();
        let original = tool.0.source_driver("original").unwrap();
        assert_eq!(original.slots, json!({}));
        let bindings = tool.0.driver_bindings(original, &root, None).unwrap();
        let files = bindings["files"].as_object().unwrap();
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["codec", "driver", "pool"]
        );
        assert_eq!(bindings["lock_files"], json!({}));

        // An input file is execution-affecting: its bytes bind the recorded revision.
        let before = tool.0.original_revision(&root, "original").unwrap();
        std::fs::write(temp.path().join("pool.jsonl"), "changed").unwrap();
        assert_ne!(tool.0.original_revision(&root, "original").unwrap(), before);

        // The target driver's input lock files resolve at load, its input artifacts in the workspace after `prepare`.
        let workspace = root.join("migrated");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("lib.so"), "lib").unwrap();
        let prepared = PreparedOutput {
            artifacts: [("lib".to_owned(), "lib.so".into())].into(),
            target_artifact: None,
        };
        let bindings = tool
            .0
            .driver_bindings(&tool.0.target, &root, Some((&workspace, &prepared)))
            .unwrap();
        assert_eq!(
            bindings["lock_files"],
            json!({"deps": temp.path().join("deps.lock")})
        );
        assert_eq!(
            bindings["artifacts"],
            json!({"lib": workspace.join("lib.so")})
        );
        assert!(tool.0.driver_bindings(&tool.0.target, &root, None).is_err());

        let (_temp, tool) = inc_fixture(|manifest| {
            manifest["sources"]["original"]["driver"]["inputs"] = json!({"artifacts": ["lib"]});
        });
        let err = tool.err().expect("original driver with input artifacts");
        assert!(
            err.contains("inputs cannot name prepared artifacts"),
            "{err}"
        );
    }

    /// Command references (tool protocol §2.2, §2.4, §5.3): a bound file moving keeps the baseline.
    #[cfg(unix)]
    mod references {
        use std::fs;

        use ata_types::json::serde_json::{Value as Json, json};

        use super::inc_fixture;

        #[test]
        fn a_file_reference_keeps_the_baseline_when_the_file_moves() {
            let revision = |driver: &str, command: Json| {
                let (temp, tool) = inc_fixture(|manifest| {
                    manifest["files"]["driver"] = json!(driver);
                    for driver in ["/sources/original/driver", "/targets/target/driver"] {
                        manifest.pointer_mut(driver).unwrap()["command"] = command.clone();
                    }
                });
                // `inc_fixture` writes each file's name as its bytes: keep the driver's bytes as it moves.
                let path = temp.path().join(driver);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "driver.py").unwrap();
                let root = temp.path().canonicalize().unwrap();
                tool.unwrap()
                    .0
                    .original_revision(&root, "original")
                    .unwrap()
            };
            let reference = json!(["python3", {"file": "driver"}]);
            assert_eq!(
                revision("driver.py", reference.clone()),
                revision("vendor/driver.py", reference)
            );
            // A path spelling is part of the declared entry, so moving the file changes the baseline.
            assert_ne!(
                revision("driver.py", json!(["python3", "driver.py"])),
                revision("vendor/driver.py", json!(["python3", "vendor/driver.py"]))
            );
        }
    }
}
