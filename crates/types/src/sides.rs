//! Sides as the kernel sees them. The host implements these interfaces; the kernel
//! exchanges only scenarios and point-keyed observations with it, never execution instructions.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::contract::{CompareSettings, Contract, Rule};
use crate::policy::{ToolCheckerSpec, ToolPolicyDefaults};
use crate::scenario::{ExecutionReply, Scenario};
use crate::sealed::SealedEntry;

/// A side failed (build error, crash, malformed reply, timeout), as opposed to the program
/// under test raising, which is an observed `result.error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideError {
    /// What went wrong.
    pub message: String,
}

/// A side's identity and supported observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideIdentity {
    /// The installed tool name.
    pub tool: String,
    /// The tool version.
    pub version: String,
    /// The tool's source name (original side) or target name (target side).
    pub name: String,
    /// Supported observation component names; empty for the original side.
    pub observations: Vec<String>,
}

/// Whether `name` is an `x-` extension member followed by the shared name pattern.
pub(crate) fn is_extension_member(name: &str) -> bool {
    name.strip_prefix("x-")
        .is_some_and(crate::scenario::is_name)
}

/// Identity of an external verification component (a checker).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentIdentity {
    /// Component name matching the shared name pattern.
    pub name: String,
    /// Non-empty component version string.
    pub version: String,
    /// Content digest (`sha256:`) of the component artifact.
    pub digest: String,
}

/// Verdict status of an evidence item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceStatus {
    /// The check passed.
    Pass,
    /// The check failed.
    Fail,
    /// The check was not executed.
    NotRun,
}

impl EvidenceStatus {
    /// The wire name for this evidence status.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotRun => "not-run",
        }
    }
}

/// One structured evidence item emitted by a configured checker check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceItem {
    /// Schema id (`urn:ata-protocol:schema:evidence:1`).
    pub schema: String,
    /// Policy check name that requested this item, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Evidence kind (`"differential"`, `"independence"`, or an `x-` extension kind).
    pub kind: String,
    /// Human-readable claim evaluated by the checker.
    pub claim: String,
    /// Digest of the scenarios covered by this item.
    pub scenarios_digest: String,
    /// Identity of the checker that produced this item.
    pub checker: ComponentIdentity,
    /// Artifact bindings attested by this evidence item.
    pub bound: BTreeMap<String, String>,
    /// Outcome status of the check.
    pub status: EvidenceStatus,
}

impl EvidenceItem {
    /// Encode this evidence item as a JSON value matching `schemas/evidence.schema.json`.
    pub fn to_json(&self) -> Json {
        serde_json::to_value(self).expect("evidence items serialize")
    }
}

/// Request sent by the kernel to execute a policy-configured checker check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckerRequest {
    /// Policy check name.
    pub check: String,
    /// Evidence kind required by the policy.
    pub kind: String,
    /// Checker name required by the policy.
    pub checker: String,
    /// Scenario ids the checker must evaluate.
    pub scenario_ids: Vec<String>,
    /// Kernel-supplied artifact bindings (e.g., `policy`, `contract`, `baseline-set`).
    pub kernel_bound: BTreeMap<String, String>,
    /// Binding keys required by the gate policy.
    pub bound_keys: Vec<String>,
}

/// A discovered unit and the source language/runtime it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredUnit {
    /// Opaque unit id.
    pub id: String,
    /// Source name declared in the tool manifest (empty only for legacy bare-string log lines).
    pub source: String,
}

impl Serialize for DiscoveredUnit {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.source.is_empty() {
            serializer.serialize_str(&self.id)
        } else {
            use serde::ser::SerializeStruct;
            let mut state = serializer.serialize_struct("DiscoveredUnit", 2)?;
            state.serialize_field("id", &self.id)?;
            state.serialize_field("source", &self.source)?;
            state.end()
        }
    }
}

impl<'de> Deserialize<'de> for DiscoveredUnit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Bare(String),
            Object { id: String, source: String },
        }
        match Wire::deserialize(deserializer)? {
            Wire::Bare(id) => Ok(Self {
                id,
                source: String::new(),
            }),
            Wire::Object { id, source } => Ok(Self { id, source }),
        }
    }
}

/// One passed `required_commands` check (tool protocol §2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrerequisiteResult {
    /// The stdout the check printed, one final LF or CRLF removed.
    pub stdout: String,
    /// Whether the entry declares a `version` or `pattern` rule, which this stdout satisfied.
    /// Such an entry accepts other stdout at reproduction and sealing (tool protocol §5.3).
    pub ruled: bool,
}

/// Why the current source prerequisite results do not reproduce the `recorded` stdout of a
/// baseline, naming each prerequisite; `None` when they do. A ruled result reproduces with any
/// stdout, since its check passed; any other result needs the recorded stdout.
pub fn prerequisite_drift(
    recorded: &BTreeMap<String, String>,
    current: &BTreeMap<String, PrerequisiteResult>,
) -> Option<String> {
    let mut reasons = Vec::new();
    for (name, stdout) in recorded {
        match current.get(name) {
            Some(now) if now.ruled || now.stdout == *stdout => {}
            Some(_) => reasons.push(format!(
                "source prerequisite {name:?} printed other stdout than the baseline records"
            )),
            None => reasons.push(format!(
                "source prerequisite {name:?} recorded in the baseline was not checked"
            )),
        }
    }
    for name in current.keys().filter(|name| !recorded.contains_key(*name)) {
        reasons.push(format!(
            "source prerequisite {name:?} is not recorded in the baseline"
        ));
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// The original side bound to a project.
pub trait OriginalSide {
    /// The original side's identity for a specific declared source.
    fn identity_for(&self, source: &str) -> SideIdentity;

    /// Distinct opaque unit ids and their sources for the pinned session.
    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError>;
    /// The original revision of one unit on its source: everything a recording depends on
    /// except the scenario pool.
    fn revision(&mut self, unit: String, source: String) -> Result<String, SideError>;
    /// The unit's scenario pool, in pool order; empty for a pool without records.
    fn pool(&mut self, unit: String) -> Result<Vec<Scenario>, SideError>;
    /// Execute scenarios on the original side for `source`, returning `(revision, reply)`.
    /// The kernel, not the side, checks completeness and builds the baseline set.
    fn run_scenarios(
        &mut self,
        unit: String,
        source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError>;
    /// The results of `source`'s `required_commands` checks (tool protocol §2.1), by
    /// prerequisite name. The side runs the checks before its first launch for `source` and
    /// returns the same results for the rest of its collection; a failed check is an error
    /// naming the prerequisite.
    fn required_commands(
        &mut self,
        _source: &str,
    ) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        Ok(BTreeMap::new())
    }
}

/// Which source a batch of sealed inputs was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MadeFrom {
    /// The inputs the unit started with.
    Start,
    /// Inputs that were added later.
    Added,
    /// Registered custom generators for the unit.
    Generator,
}

/// What the kernel asks for when it needs a batch of sealed inputs.
#[derive(Debug, Clone)]
pub struct MakeBatch {
    /// The opaque unit id.
    pub unit: String,
    /// The unit's source name.
    pub source: String,
    /// The original revision of the active baseline; the original must still have it.
    pub revision: String,
    /// Which source this batch is made from (`Start`, `Added`, or `Generator`).
    pub made_from: MadeFrom,
    /// The inputs to vary (empty for `MadeFrom::Generator`).
    pub inputs: Vec<Scenario>,
    /// Scenario ids that must not be made again.
    pub known_ids: BTreeSet<String>,
    /// The contract in force. Its `excluded` and `match-type` rules, and nothing else in it, relax
    /// the comparison of the two runs.
    pub contract: Contract,
    /// How many inputs the check needs at least.
    pub minimum: u64,
}

/// Inputs made for a [`MakeBatch`], each with what the original answered.
#[derive(Debug, Clone, Default)]
pub struct MadeBatch {
    /// Inputs whose two runs on the original were complete and equal.
    pub entries: Vec<SealedEntry>,
    /// Dropped because the original failed on them or answered incompletely.
    pub failed: u64,
    /// Dropped because the two runs disagreed.
    pub changing: u64,
    /// Whether no more different inputs can be made. When fewer than the minimum were kept and
    /// this is `false`, the time or the number of attempts ran out.
    pub exhausted: bool,
}

/// Makes sealed inputs. The kernel stores them before the target sees any.
pub trait SealedInputs {
    /// Whether `unit` has any registered custom generators to run for a `MadeFrom::Generator` batch.
    fn has_generators(&self, _unit: &str) -> bool {
        false
    }

    /// Vary the given inputs (or invoke registered generators) and run each new one twice on the
    /// original.
    fn make(&mut self, request: MakeBatch) -> Result<MadeBatch, SideError>;
}

/// The target side bound to a project and a target workspace.
pub trait TargetSide {
    /// Refuse when what was loaded to run has changed since.
    fn require_current(&self) -> Result<(), SideError> {
        Ok(())
    }

    /// The selected target's identity and required capabilities.
    fn identity(&self) -> SideIdentity;

    /// The target revision of one unit.
    fn revision(&mut self, unit: String) -> Result<String, SideError>;
    /// The target revision without running a program or writing a file; `None` when only a
    /// program could tell it, such as a build step.
    fn revision_at_rest(&mut self, _unit: String) -> Result<Option<String>, SideError> {
        Ok(None)
    }
    /// Prepare (build), returning the revision prepared.
    fn prepare(&mut self, unit: String) -> Result<String, SideError>;
    /// Execute the given scenarios on the target at `revision`. Inputs only. Fails when the
    /// target revision is not `revision` before or after execution.
    fn run(
        &mut self,
        unit: String,
        revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, SideError>;
    /// Declared checker component identities available on this target.
    fn checkers(&self) -> Result<Vec<ComponentIdentity>, SideError> {
        Ok(Vec::new())
    }
    /// Whether this target accepts units from the given source.
    fn accepts_source(&self, _source: &str) -> bool {
        true
    }
    /// Optional tool-level comparison settings for the given source × target combination.
    fn default_compare(&self, _source: &str) -> Option<CompareSettings> {
        None
    }
    /// Optional tool-level `may-differ` rules for the given source × target combination.
    fn default_may_differ(&self, _source: &str) -> Vec<Rule> {
        Vec::new()
    }
    /// Optional tool-level policy defaults for the given source × target combination.
    fn default_policy(&self, _source: &str) -> Option<ToolPolicyDefaults> {
        None
    }
    /// Tool-declared checker specifications for default/strict gate execution.
    fn default_checkers(&self) -> Result<Vec<ToolCheckerSpec>, SideError> {
        Ok(Vec::new())
    }
    /// Run a policy-configured checker check at `revision`. Fails when the target revision is
    /// not `revision` before or after the check.
    fn run_check(
        &mut self,
        _unit: String,
        _revision: String,
        _request: CheckerRequest,
    ) -> Result<EvidenceItem, SideError> {
        Err(SideError {
            message: "target does not support configured checker checks".into(),
        })
    }
    /// The results of the session target's `required_commands` checks (tool protocol §2.1), by
    /// prerequisite name. The side runs the checks before its first launch and returns the
    /// same results for the rest of its collection; a failed check is an error naming the
    /// prerequisite.
    fn required_commands(&mut self) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        Ok(BTreeMap::new())
    }
}
