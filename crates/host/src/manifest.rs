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
    ToolSession,
    command::{Argv, Scope},
    contribution, host_command, json,
};

mod checker;
mod operation;
mod read;
mod revision;
mod snapshot;

use self::{
    operation::{Operation, operation_entry, reply},
    read::bindings,
    revision::{byte_digest, canonicalize, resolve_prepared_artifact, view_digest},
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

impl Driver {
    fn search_path(&self) -> Cow<'_, OsStr> {
        self.env.get("PATH").map_or_else(
            || Cow::Owned(env::var_os("PATH").unwrap_or_default()),
            |path| Cow::Borrowed(OsStr::new(path)),
        )
    }
}

pub(super) fn utf8_path<'a>(path: &'a Path, key: &str) -> Result<&'a str, String> {
    path.to_str()
        .ok_or_else(|| format!("binding {key:?} path must be UTF-8"))
}

#[cfg(test)]
mod tests;
