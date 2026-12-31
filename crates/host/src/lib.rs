//! The tool host: loads a tool manifest and runs the tool as the original and target sides.
//!
//! - `manifest`, `snapshot`: manifest validation and bindings; content-addressed snapshots.
//! - `driver`: the runner-side driver session and its `batch` / `sequence` exchanges.
//! - `process`: subprocess lifecycle and host commands.
//! - `folder`, `working_copy`: folders bound as evidence, and the copies of files that programs
//!   run in.
//! - `operation`: manifest `discover`/`prepare` composition, the command runner and the shipped
//!   `default` operations.
//! - `checker`: manifest checkers and their one-shot `run_check`.
//! - `prerequisite`: a side's `required_commands` checks and the executables they pin.
//! - `json`: strict manifest JSON and command argument resolution.
//! - `copy_scan`, `multiply`: the shipped language-neutral components.
//! - `store`: the filesystem state store (`FsStore`): objects, signed history, locking and
//!   local enrollment.

mod checker;
pub mod copy_scan;
mod driver;
pub mod folder;
mod json;
mod manifest;
pub mod multiply;
pub mod operation;
mod prerequisite;
mod process;
mod snapshot;
pub mod store;
pub mod working_copy;

pub use process::{
    Capture, DEFAULT_MEMORY_MB, MAX_MEMORY_MB, MemoryMonitor, ProcessTree, ProgramRun,
    STRIPPED_ENV, copy_file, exit_code, free_space, memory_bytes_of_mb, run_program,
    total_memory_bytes,
};

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use ata_types::{
    contract::{CompareSettings, Rule},
    json::serde_json::{self, Value as Json},
    policy::{ToolCheckerSpec, ToolPolicyDefaults},
    scenario::{ExecutionReply, Scenario},
    sides::{
        CheckerRequest, ComponentIdentity, DiscoveredUnit, EvidenceItem, OriginalSide,
        PrerequisiteResult, SideError, SideIdentity, TargetSide,
    },
    state::{StagedObject, ToolSnapshot},
};

use crate::{
    driver::Client,
    folder::Kind,
    manifest::{Driver, Manifest},
    prerequisite::{Checked, Pins},
};

/// Filename of a manifest in a directory.
pub const MANIFEST_FILE: &str = "ata-manifest.json";

/// Resolve a bare executable name on `search` the way the host resolves a command's executable
/// (tool protocol §2.4): only absolute entries, only directly executable files.
pub fn search_path(name: &str, search: &std::ffi::OsStr) -> Result<PathBuf, String> {
    json::search_path(name, search)
}

/// Check a portable relative path without `..` segments (tool protocol §2.4), as slot and reply
/// paths must be, and return it as a relative native path.
pub fn portable_path(path: &str) -> Result<PathBuf, String> {
    json::reply_path(path)
}

/// Content digest (`sha256:`) of the running ATA host executable, used to stamp built-in
/// fuzzer provenance.
pub fn host_identity_digest() -> Result<String, String> {
    let exe = process::executable()?;
    let identity = process::identity(&exe)?;
    identity["digest"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "host identity missing digest".to_owned())
}

/// A validated tool manifest, ready to bind to session sides.
///
/// The runner reads a unit's scenario pool (ADR-016 records, `scenario_id` checked against
/// the body), launches the manifest's driver for the side and executes the selection with the
/// driver's declared shape: `batch` (one `execute`) or `sequence` (`begin` and one `step` per
/// step, ADR-018). Either way the host receives point-keyed observations and scenario
/// failures; the kernel never sees steps or the execution shape. Discovery returns the
/// tool's opaque unit ids.
///
/// A manifest declares one source and named targets; a tool binds to one target at load,
/// whose section (`prepare`, `driver`, `checkers`, own `files` and `lock_files`) joins the
/// top level. ATA only checks that the names are declared, never interprets them. Target
/// evidence binds the manifest view (the manifest with `targets` reduced to the session
/// target) and its visible files, so editing another target leaves it valid.
///
/// Tool manifests use `scenario_pools` (unit to input JSONL file binding),
/// `original_files` and `shared_files` (files and folders relative to the session root) and
/// `env` (driver environment additions). The host checks the common `observations`
/// slot and that `value_codec` names one of the driver's file bindings, then
/// passes the slots unchanged. Driver `initialize` carries `bindings`: the
/// driver's `files` and declared `inputs` resolved to absolute paths; input `artifacts`
/// (target driver only) are resolved in the workspace after `prepare`. Only a source driver can
/// receive original files. Before launch the runner refuses a
/// scenario that declares a component the driver does not declare.
/// The original driver resolves its paths against the project root; the
/// target driver resolves them against the workspace. `prepare` builds or locates the
/// target; the host binds the bytes of the artefacts it names in the target revision. A
/// prepared path may refer to a symlink in the workspace; these processes are not a sandbox.
///
/// The runner is this built-in loop; a tool cannot replace it. Operations run in `default`,
/// `own` or `refine` mode; [`operation`] implements the shipped defaults.
pub struct Tool(Arc<Manifest>);

/// Read-only view of a source's driver configuration for `ata add --record`.
#[derive(Debug, Clone)]
pub struct SourceDriverInfo {
    /// Driver name from the manifest (e.g. `"http-sequence"`, `"command"`).
    pub name: String,
    /// Observation components declared in the manifest (`slots.observations`).
    pub observations: Vec<String>,
    /// Driver `slots` JSON object.
    pub slots: Json,
    /// Resolved driver `initialize` bindings JSON object (with project files resolved in `root`).
    pub bindings: Json,
    /// Environment variables declared on the driver.
    pub env: BTreeMap<String, String>,
}

/// Session information provided to tool operations.
#[derive(Clone)]
pub struct ToolSession {
    /// Absolute project path.
    pub root: PathBuf,
    /// Absolute target workspace path.
    pub workspace: PathBuf,
    /// The session's target name, pinned at `init`; one the manifest declares.
    pub target: String,
    /// The source the session was pinned to with `--source`, if any.
    pub source: Option<String>,
}

/// The tool's discover, revision and record implementation.
pub struct ToolOriginal {
    manifest: Arc<Manifest>,
    session: ToolSession,
    /// Each source's prerequisite checks, run once before its first launch.
    checked: BTreeMap<String, Result<Checked, String>>,
}

/// The tool's prebuilt prepare and replay implementation.
pub struct ToolTarget {
    manifest: Arc<Manifest>,
    session: ToolSession,
    prepared: Option<Prepared>,
    reuse_prepared: bool,
    /// The target's prerequisite checks, run once before its first launch.
    checked: Option<Result<Checked, String>>,
}

struct Prepared {
    unit: String,
    revision: String,
    output: manifest::PreparedOutput,
}

impl Tool {
    /// Read a manifest at an installed path, validate its name and resolve its target: `None`
    /// selects the only declared target; a named target must be declared and accept at least
    /// one declared source. ATA never interprets source or target names.
    pub fn load(path: PathBuf, name: String, target: Option<&str>) -> Result<Self, SideError> {
        let path = std::path::absolute(path).map_err(|err| failure(err.to_string()))?;
        let manifest = Manifest::read(path.clone(), Some(&name), target)
            .map_err(|err| failure(format!("{}: {err}", path.display())))?;
        Ok(Self(Arc::new(manifest)))
    }

    /// Read a manifest at an explicit path (`--manifest`), accepting its declared `name` without
    /// matching an installed directory name.
    pub fn load_manifest(path: PathBuf, target: Option<&str>) -> Result<Self, SideError> {
        let path = std::path::absolute(path).map_err(|err| failure(err.to_string()))?;
        let manifest = Manifest::read(path.clone(), None, target)
            .map_err(|err| failure(format!("{}: {err}", path.display())))?;
        Ok(Self(Arc::new(manifest)))
    }

    /// The manifest's declared tool name.
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// What the author of the manifest tells the agent, if anything.
    pub fn note(&self) -> Option<&str> {
        self.0.note.as_deref()
    }

    /// All source names declared in the manifest, in sorted order.
    pub fn source_names(&self) -> Vec<String> {
        self.0.sources.keys().cloned().collect()
    }

    /// Whether the manifest declares the given source name.
    pub fn has_source(&self, source: &str) -> bool {
        self.0.sources.contains_key(source)
    }

    /// Whether the resolved target accepts the given source name.
    pub fn accepts_source(&self, source: &str) -> bool {
        self.0.accepted_sources.contains_key(source)
    }

    /// The resolved target name.
    pub fn target_name(&self) -> &str {
        &self.0.target_name
    }

    /// Optional comparison settings declared for the given source × resolved target combination.
    pub fn compare_for(&self, source: &str) -> Option<CompareSettings> {
        self.0
            .accepted_sources
            .get(source)
            .and_then(|combo| combo.compare)
    }

    /// Tool-level `may-differ` rules declared for the given source × resolved target combination.
    pub fn may_differ_for(&self, source: &str) -> Vec<Rule> {
        self.0
            .accepted_sources
            .get(source)
            .map(|combo| combo.may_differ.clone())
            .unwrap_or_default()
    }

    /// Effective tool-level policy defaults for the given source × resolved target combination
    /// (combination overrides target field-by-field).
    pub fn policy_for(&self, source: &str) -> Option<ToolPolicyDefaults> {
        self.0.policy_for(source)
    }

    /// Target-level policy defaults declared on the resolved target, if any.
    pub fn target_policy(&self) -> Option<ToolPolicyDefaults> {
        self.0
            .target_policy
            .as_ref()
            .filter(|p| !p.is_empty())
            .cloned()
    }

    /// Resolved checker specifications declared on the resolved target.
    pub fn checker_specs(&self) -> Result<Vec<ToolCheckerSpec>, SideError> {
        self.0.checker_specs().map_err(failure)
    }

    /// Capture the manifest and all its bound files as a content-addressed tool snapshot.
    pub fn capture_snapshot(&self) -> Result<(ToolSnapshot, Vec<StagedObject>), SideError> {
        self.0.capture_snapshot().map_err(failure)
    }

    /// The manifest as it was loaded: what runs is read from this and from nothing else.
    pub fn manifest(&self) -> &Json {
        &self.0.json
    }

    /// Resolved original-side driver configuration for `source` in `root`, for `ata add --record`.
    pub fn source_driver_info(
        &self,
        source: &str,
        root: &Path,
    ) -> Result<SourceDriverInfo, SideError> {
        let driver = self.0.source_driver(source).map_err(failure)?;
        let bindings = self
            .0
            .driver_bindings(driver, root, None)
            .map_err(failure)?;
        Ok(SourceDriverInfo {
            name: driver.name.clone(),
            observations: driver.observations.clone(),
            slots: driver.slots.clone(),
            bindings,
            env: driver.env.clone(),
        })
    }

    /// Project-relative paths declared under `original_files` in the manifest.
    pub fn original_file_paths(&self) -> Vec<(String, PathBuf)> {
        self.0.originals.clone().into_iter().collect()
    }

    /// Project-relative paths declared under `shared_files` in the manifest.
    pub fn shared_file_paths(&self) -> Vec<(String, PathBuf)> {
        self.0.shared.clone().into_iter().collect()
    }

    /// The names that the manifest leaves out of every bound folder.
    pub fn ignored_names(&self) -> Vec<String> {
        self.0.ignored_names.clone()
    }

    /// Where the original files are in the project at `root`, with every link followed.
    pub fn original_places(&self, root: &Path) -> Vec<PathBuf> {
        self.0.original_places(root)
    }

    /// Sorted distinct `pass_env` variable names declared in driver slots for the target
    /// (and optional `source`). Values are never read or returned.
    pub fn driver_pass_env(&self, source: Option<&str>) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        let collect = |slots: &serde_json::Value, out: &mut std::collections::BTreeSet<String>| {
            if let Some(entries) = slots.get("pass_env").and_then(serde_json::Value::as_array) {
                for entry in entries {
                    if let Some(name) = entry.as_str() {
                        out.insert(name.to_owned());
                    }
                }
            }
        };
        collect(&self.0.target.slots, &mut names);
        if let Some(source) = source
            && let Some(driver) = self.0.sources.get(source)
        {
            collect(&driver.slots, &mut names);
        }
        names.into_iter().collect()
    }

    /// Non-default `memory_mb` slot value configured on the target or `source` driver, if any.
    ///
    /// Ignores an explicit `DEFAULT_MEMORY_MB` on one side so it cannot shadow a non-default
    /// setting (such as `0` = off or a raised ceiling) on the other side.
    pub fn driver_memory_mb(&self, source: Option<&str>) -> Option<u64> {
        let non_default = |slots: &serde_json::Value| {
            slots
                .get("memory_mb")
                .and_then(Json::as_u64)
                .filter(|&mb| mb != DEFAULT_MEMORY_MB)
        };
        non_default(&self.0.target.slots).or_else(|| {
            source
                .and_then(|name| self.0.sources.get(name))
                .and_then(|driver| non_default(&driver.slots))
        })
    }

    /// Refuse project files that would hand original files to the target, or that share a
    /// place with its workspace (tool protocol §2.1).
    pub fn check_project_files(&self, root: &Path, workspace: &Path) -> Result<(), SideError> {
        self.0.check_project_files(root, workspace).map_err(failure)
    }

    /// Bind the manifest's source driver to the session as the original side.
    pub fn original(&self, session: ToolSession) -> ToolOriginal {
        ToolOriginal {
            manifest: Arc::clone(&self.0),
            session,
            checked: BTreeMap::new(),
        }
    }

    /// Bind the resolved target section's driver, `prepare` and checkers to the session.
    pub fn target(&self, session: ToolSession) -> ToolTarget {
        ToolTarget {
            manifest: Arc::clone(&self.0),
            session,
            prepared: None,
            reuse_prepared: false,
            checked: None,
        }
    }
}

impl ToolSession {
    /// Refuse the manifest's project files where they overlap in this project.
    fn check(&self, manifest: &Manifest) -> Result<(), String> {
        manifest.check_project_files(&self.root, &self.workspace)
    }

    fn operation_input(&self) -> Result<Json, String> {
        let mut input = serde_json::json!({
            "root": self.root.to_str().ok_or("session root must be UTF-8")?,
            "workspace": self.workspace.to_str().ok_or("session workspace must be UTF-8")?,
            "target": self.target,
        });
        if let Some(source) = &self.source {
            input["source"] = source.as_str().into();
        }
        Ok(input)
    }
}

impl OriginalSide for ToolOriginal {
    fn identity_for(&self, source: &str) -> SideIdentity {
        identity(&self.manifest, source, Vec::new())
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        let session = self.session.operation_input().map_err(failure)?;
        self.manifest.discover(&session).map_err(failure)
    }

    fn revision(&mut self, unit: String, source: String) -> Result<String, SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        // A unit without a pool has no recording to revise.
        self.manifest.pool(&unit).map_err(failure)?;
        self.session.check(&self.manifest).map_err(failure)?;
        self.manifest
            .original_revision(&self.session.root, &source)
            .map_err(failure)
    }

    fn pool(&mut self, unit: String) -> Result<Vec<Scenario>, SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        let path = self.manifest.pool(&unit).map_err(failure)?;
        let bytes = json::read(&path).map_err(failure)?;
        read_pool(&bytes).map_err(|err| failure(format!("{}: {err}", path.display())))
    }

    fn required_commands(
        &mut self,
        source: &str,
    ) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        self.check(source).map_err(failure)?;
        self.checked(source)
            .map(|checked| checked.results.clone())
            .map_err(failure)
    }

    fn run_scenarios(
        &mut self,
        unit: String,
        source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        self.run_unit_scenarios(&unit, &source, &scenarios)
            .map_err(failure)
    }
}

impl ToolOriginal {
    /// Run `source`'s prerequisite checks on first use; their outcome holds for the collection.
    fn check(&mut self, source: &str) -> Result<(), String> {
        if !self.checked.contains_key(source) {
            let checked = self.manifest.check_source(source);
            self.checked.insert(source.to_owned(), checked);
        }
        self.checked(source).map(drop)
    }

    /// The outcome of `source`'s prerequisite checks; launching needs them checked.
    fn checked(&self, source: &str) -> Result<&Checked, String> {
        match self.checked.get(source) {
            Some(Ok(checked)) => Ok(checked),
            Some(Err(err)) => Err(err.clone()),
            None => Err(format!("source {source:?} prerequisites were not checked")),
        }
    }

    fn run_unit_scenarios(
        &mut self,
        unit: &str,
        source: &str,
        scenarios: &[Scenario],
    ) -> Result<(String, ExecutionReply), String> {
        self.check(source)?;
        self.manifest.pool(unit)?;
        self.session.check(&self.manifest)?;
        let revision = self
            .manifest
            .original_revision(&self.session.root, source)?;
        let original = self.manifest.source_driver(source)?;
        let reply = execute(
            &self.manifest,
            original,
            self.manifest
                .driver_bindings(original, &self.session.root, None)?,
            "original",
            &self.session.root,
            scenarios,
            &self.checked(source)?.pins,
        )?;
        Ok((revision, reply))
    }
}

impl TargetSide for ToolTarget {
    fn identity(&self) -> SideIdentity {
        identity(
            &self.manifest,
            &self.manifest.target_name,
            self.manifest.target.observations.clone(),
        )
    }

    fn revision(&mut self, unit: String) -> Result<String, SideError> {
        self.checked().map_err(failure)?;
        self.inspect(unit)
            .map(|prepared| prepared.revision)
            .map_err(failure)
    }

    fn require_current(&self) -> Result<(), SideError> {
        self.manifest.ensure_current().map_err(failure)
    }

    fn revision_at_rest(&mut self, _unit: String) -> Result<Option<String>, SideError> {
        self.manifest.ensure_current().map_err(failure)?;
        self.session.check(&self.manifest).map_err(failure)?;
        let Some(output) = self.manifest.prepared_at_rest().map_err(failure)? else {
            return Ok(None);
        };
        self.manifest
            .target_revision(&self.session.root, &self.session.workspace, &output)
            .map(Some)
            .map_err(failure)
    }

    fn prepare(&mut self, unit: String) -> Result<String, SideError> {
        if self.reuse_prepared
            && let Some(prepared) = &self.prepared
            && prepared.unit == unit
        {
            self.reuse_prepared = false;
            return Ok(prepared.revision.clone());
        }
        self.reuse_prepared = false;
        self.prepared = None;
        self.checked().map_err(failure)?;
        let prepared = self.inspect(unit).map_err(failure)?;
        let revision = prepared.revision.clone();
        self.prepared = Some(prepared);
        Ok(revision)
    }

    fn run(
        &mut self,
        unit: String,
        revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, SideError> {
        self.replay(unit, revision, &scenarios).map_err(failure)
    }

    fn checkers(&self) -> Result<Vec<ComponentIdentity>, SideError> {
        self.manifest.checkers().map_err(failure)
    }

    fn accepts_source(&self, source: &str) -> bool {
        self.manifest.accepted_sources.contains_key(source)
    }

    fn default_compare(&self, source: &str) -> Option<CompareSettings> {
        self.manifest
            .accepted_sources
            .get(source)
            .and_then(|combo| combo.compare)
    }

    fn default_may_differ(&self, source: &str) -> Vec<Rule> {
        self.manifest
            .accepted_sources
            .get(source)
            .map(|combo| combo.may_differ.clone())
            .unwrap_or_default()
    }

    fn default_policy(&self, source: &str) -> Option<ToolPolicyDefaults> {
        self.manifest.policy_for(source)
    }

    fn default_checkers(&self) -> Result<Vec<ToolCheckerSpec>, SideError> {
        let has_target_artifact = self
            .prepared
            .as_ref()
            .is_none_or(|p| p.output.target_artifact.is_some());
        self.manifest
            .checker_specs_with_target_artifact(has_target_artifact)
            .map_err(failure)
    }

    fn run_check(
        &mut self,
        unit: String,
        revision: String,
        request: CheckerRequest,
    ) -> Result<EvidenceItem, SideError> {
        self.execute_check(unit, revision, &request)
            .map_err(failure)
    }

    fn required_commands(&mut self) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        self.checked()
            .map(|checked| checked.results.clone())
            .map_err(failure)
    }
}

impl ToolTarget {
    /// Run `prepare` once before gating so callers (such as copy scan) can inspect the prepared
    /// artifacts while the subsequent kernel `TargetSide::prepare` call reuses the same
    /// prepared output without re-running the build step. Returns the prepared files, for a
    /// folder the files that it holds.
    pub fn prepare_once_for_gate(&mut self, unit: String) -> Result<Vec<PathBuf>, SideError> {
        self.reuse_prepared = false;
        self.prepared = None;
        self.checked().map_err(failure)?;
        let prepared = self.inspect(unit).map_err(failure)?;
        let artifacts = self.artifact_files(&prepared.output).map_err(failure)?;
        self.prepared = Some(prepared);
        self.reuse_prepared = true;
        Ok(artifacts)
    }

    fn artifact_files(&self, output: &manifest::PreparedOutput) -> Result<Vec<PathBuf>, String> {
        let (root, workspace) = (&self.session.root, &self.session.workspace);
        let mut files = Vec::new();
        for key in output.artifacts.keys() {
            let artifact = manifest::prepared_artifact(root, workspace, output, key)?;
            if !artifact.is_folder {
                files.push(artifact.path);
                continue;
            }
            // The revision has just refused links that lead to a place they must not.
            for entry in artifact.entries(&self.manifest.ignored_names, &[])? {
                if matches!(entry.kind, Kind::File) {
                    files.push(artifact.path.join(entry.path));
                }
            }
        }
        Ok(files)
    }

    /// The target's prerequisite checks, run on first use and kept for the collection.
    fn checked(&mut self) -> Result<&Checked, String> {
        self.checked
            .get_or_insert_with(|| self.manifest.check_target())
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The executables the target's passed checks pinned; launching needs them checked.
    fn pins(&self) -> Result<&Pins, String> {
        match &self.checked {
            Some(Ok(checked)) => Ok(&checked.pins),
            Some(Err(err)) => Err(err.clone()),
            None => Err("target prerequisites were not checked".into()),
        }
    }

    fn inspect(&self, unit: String) -> Result<Prepared, String> {
        self.session.check(&self.manifest)?;
        let output =
            self.manifest
                .prepare(&self.session.operation_input()?, &unit, self.pins()?)?;
        let revision =
            self.manifest
                .target_revision(&self.session.root, &self.session.workspace, &output)?;
        Ok(Prepared {
            unit,
            revision,
            output,
        })
    }

    fn replay(
        &self,
        unit: String,
        revision: String,
        scenarios: &[Scenario],
    ) -> Result<ExecutionReply, String> {
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.unit == unit && p.revision == revision)
            .ok_or("target revision was not prepared for this unit")?;
        self.ensure_revision(prepared)?;
        let driver = &self.manifest.target;
        let bindings = self.manifest.driver_bindings(
            driver,
            &self.session.root,
            Some((&self.session.workspace, &prepared.output)),
        )?;
        let reply = execute(
            &self.manifest,
            driver,
            bindings,
            "target",
            &self.session.workspace,
            scenarios,
            self.pins()?,
        )?;
        // Reinspect the prebuilt workspace: a file added during execution can
        // affect resolution even when all previous artefacts are intact.
        if self.inspect(unit)?.revision != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(reply)
    }

    fn ensure_revision(&self, prepared: &Prepared) -> Result<(), String> {
        self.manifest.ensure_current()?;
        self.session.check(&self.manifest)?;
        let actual = self.manifest.target_revision(
            &self.session.root,
            &self.session.workspace,
            &prepared.output,
        )?;
        if actual != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(())
    }

    fn execute_check(
        &self,
        unit: String,
        revision: String,
        request: &CheckerRequest,
    ) -> Result<EvidenceItem, String> {
        let prepared = self
            .prepared
            .as_ref()
            .filter(|p| p.unit == unit && p.revision == revision)
            .ok_or("target revision was not prepared for this unit")?;
        self.ensure_revision(prepared)?;
        let item = self.manifest.run_checker(
            &unit,
            &self.session,
            &prepared.output,
            request,
            self.pins()?,
        )?;
        // Reinspect the prebuilt workspace: a file added or changed during checker
        // execution invalidates the run, just as during replay.
        if self.inspect(unit)?.revision != prepared.revision {
            return Err("target revision changed after prepare".into());
        }
        Ok(item)
    }
}

/// Read an input-only scenario pool: one ADR-016 record per line.
fn read_pool(bytes: &[u8]) -> Result<Vec<Scenario>, String> {
    let mut lines = bytes.split(|&byte| byte == b'\n').peekable();
    let mut scenarios = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    let mut number = 0;
    while let Some(line) = lines.next() {
        number += 1;
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let record = json::parse(line).map_err(|err| format!("line {number}: {err}"))?;
        let scenario =
            Scenario::from_json(&record).map_err(|err| format!("line {number}: {err}"))?;
        if !ids.insert(scenario.scenario_id.clone()) {
            return Err(format!(
                "line {number}: repeated scenario {}",
                scenario.scenario_id
            ));
        }
        scenarios.push(scenario);
    }
    Ok(scenarios)
}

/// Launch the side's driver with its resolved `bindings` and execute the selection with its
/// declared shape. An empty selection launches nothing.
fn execute(
    manifest: &Manifest,
    driver: &Driver,
    bindings: Json,
    side: &str,
    root: &Path,
    scenarios: &[Scenario],
    pins: &Pins,
) -> Result<ExecutionReply, String> {
    if scenarios.is_empty() {
        return Ok(ExecutionReply::default());
    }
    for scenario in scenarios {
        for point in scenario.points() {
            if let Some(missing) = point
                .components
                .iter()
                .find(|c| !driver.observations.contains(c))
            {
                return Err(format!(
                    "{side} driver does not declare observation {missing:?} required by {}:{}",
                    scenario.scenario_id, point.name
                ));
            }
        }
    }
    let start_client = || -> Result<Client, String> {
        let mut client = Client::start(&mut manifest.command(driver, &bindings, pins)?)?;
        client.initialize(
            side,
            root,
            driver.slots.clone(),
            bindings.clone(),
            &driver.name,
            &driver.version,
            &driver.execution,
            &driver.observations,
        )?;
        Ok(client)
    };
    let mut client = Some(start_client()?);
    let reply = match driver.execution.as_str() {
        "batch" => driver::batch(&mut client, scenarios, start_client)?,
        _ => driver::sequence(&mut client, scenarios, start_client)?,
    };
    if let Some(client) = client {
        client.finish()?;
    }
    Ok(reply)
}

fn failure(message: impl Into<String>) -> SideError {
    SideError {
        message: message.into(),
    }
}

fn identity(manifest: &Manifest, name: &str, observations: Vec<String>) -> SideIdentity {
    SideIdentity {
        tool: manifest.name.clone(),
        version: manifest.version.clone(),
        name: name.to_owned(),
        observations,
    }
}
