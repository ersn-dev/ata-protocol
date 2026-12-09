//! Roles as the kernel sees them. The tool engine implements these interfaces; the kernel
//! exchanges only scenarios and point-keyed observations with it, never execution instructions.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::scenario::{ExecutionReply, Scenario};

/// A role failed (build error, crash, malformed reply, timeout), as opposed to the program
/// under test raising, which is an observed `result.error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleError {
    /// What went wrong.
    pub message: String,
}

/// A role's identity and declared verification capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleIdentity {
    /// The installed tool name.
    pub plugin: String,
    /// The tool version.
    pub version: String,
    /// The selected side identifier.
    pub role: String,
    /// Required check ids; empty for the original side.
    pub checks: Vec<String>,
    /// Supported observation component names; empty for the original side.
    pub observes: Vec<String>,
}

/// Whether a plugin name or role id is a valid selector.
pub fn is_selector(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', ':', '\0'])
}

/// Whether `name` is an `x-` extension member followed by the shared name pattern.
pub(crate) fn is_extension_member(name: &str) -> bool {
    name.strip_prefix("x-")
        .is_some_and(crate::scenario::is_name)
}

/// One target check result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Check id, as declared in the manifest.
    pub id: String,
    /// Whether it passed.
    pub passed: bool,
    /// Why it failed, or other detail.
    pub detail: Option<String>,
}

/// Identity of an external verification component (verifier or generator).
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

/// One structured evidence item emitted by a configured verifier check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceItem {
    /// Schema id (`urn:ata-protocol:schema:evidence:0`).
    pub schema: String,
    /// Policy check name that requested this item, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Evidence kind (`"differential"` or an `x-` extension kind).
    pub kind: String,
    /// Human-readable claim evaluated by the verifier.
    pub claim: String,
    /// Digest of the scenarios covered by this item.
    pub scenarios: String,
    /// Identity of the verifier that produced this item.
    pub verifier: ComponentIdentity,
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

/// Request sent by the kernel to execute a policy-configured verifier check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifierCheckRequest {
    /// Policy check name.
    pub check: String,
    /// Evidence kind required by the policy.
    pub kind: String,
    /// Verifier name required by the policy.
    pub verifier: String,
    /// Scenario ids the verifier must evaluate.
    pub scenario_ids: Vec<String>,
    /// Kernel-supplied artifact bindings (e.g., `policy`, `contract`, `baseline-set`).
    pub kernel_bound: BTreeMap<String, String>,
    /// Binding keys required by the gate policy.
    pub bound_keys: Vec<String>,
}

/// One original-side recording of a scope: the scenarios executed and the raw reply.
/// The kernel, not the role, checks completeness and builds the baseline set.
#[derive(Debug, Clone)]
pub struct Recording {
    /// The scope recorded.
    pub unit: String,
    /// The original side's revision of everything the recording depends on.
    pub revision: String,
    /// The scenarios executed, in pool order.
    pub scenarios: Vec<Scenario>,
    /// The engine reply.
    pub reply: ExecutionReply,
}

/// The original side bound to a repository.
pub trait SourceRole {
    /// The selected original side's identity.
    fn identity(&self) -> RoleIdentity;

    /// Distinct opaque unit ids for the pinned session; no interface description.
    fn discover(&mut self) -> Result<Vec<String>, RoleError>;
    /// The original revision of one unit.
    fn revision(&mut self, unit: String) -> Result<String, RoleError>;
    /// Execute each unit's scenario pool on the original, in request order.
    fn record(&mut self, units: Vec<String>) -> Result<Vec<Recording>, RoleError>;
}

/// The port side bound to a repository and a target workspace.
pub trait TargetRole {
    /// The selected target's identity and required capabilities.
    fn identity(&self) -> RoleIdentity;

    /// Create only missing files and list the unit's files relative to `out`.
    fn scaffold(&mut self, unit: String) -> Result<Vec<String>, RoleError>;
    /// The target revision of one unit.
    fn revision(&mut self, unit: String) -> Result<String, RoleError>;
    /// Prepare (build), returning the revision prepared.
    fn prepare(&mut self, unit: String) -> Result<String, RoleError>;
    /// Execute the given scenarios on the port at `revision`. Inputs only.
    fn run(
        &mut self,
        unit: String,
        revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, RoleError>;
    /// Target checks at `revision`.
    fn check(&mut self, unit: String, revision: String) -> Result<Vec<Check>, RoleError>;
    /// Declared verifier component identities available on this target.
    fn verifiers(&self) -> Result<Vec<ComponentIdentity>, RoleError> {
        Ok(Vec::new())
    }
    /// Run a policy-configured verifier check at `revision`.
    fn run_check(
        &mut self,
        _unit: String,
        _revision: String,
        _request: VerifierCheckRequest,
    ) -> Result<EvidenceItem, RoleError> {
        Err(RoleError {
            message: "target does not support configured verifier checks".into(),
        })
    }
}
