//! The `*Request`/`*Response` messages and options exchanged through the kernel API traits.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::error::ApiError;
use super::isolation::{CopyScanReport, ExecutionIsolation};
use crate::baseline::BaselineSet;
use crate::compare::{CompareReport, ComparisonInForce};
use crate::confidence::IndependenceSummary;
use crate::policy::{DefaultsProvenance, GateEnvironment, VerificationMode};
use crate::scenario::Scenario;
use crate::sealed::SealedEntry;
use crate::sides::DiscoveredUnit;
use crate::state::{
    Action, Decision, GateEvent, LogEvent, Proposal, RecoveryReason, Session, StagedObject,
};

/// Prepared tool snapshot descriptor and staged objects ready to commit.
#[derive(Debug, Clone)]
pub struct SnapshotCommit {
    /// Digest of the canonical `ToolSnapshot` descriptor.
    pub snapshot_digest: String,
    /// Staged objects (descriptor, manifest bytes, and bound file bytes).
    pub objects: Vec<StagedObject>,
}

/// Set up a migration session.
#[derive(Debug, Clone)]
pub struct InitRequest {
    /// Installed tool name; mutually exclusive with `manifest`.
    pub tool: Option<String>,
    /// Project-relative slash path to a tool manifest; mutually exclusive with `tool`.
    pub manifest: Option<String>,
    /// Optional source pin restricting the session to one declared source.
    pub source: Option<String>,
    /// The declared target to migrate to, resolved against the tool's manifest by the caller.
    pub target: String,
    /// Project-relative target workspace directory.
    pub workspace: String,
    /// Whether the tool manifest and bound files are snapshotted into `.ata/objects`.
    pub snapshot: bool,
    /// Initial snapshot to commit alongside initialization when `snapshot` is true.
    pub initial_snapshot: Option<SnapshotCommit>,
}

/// Replace the session's pinned tool snapshot (local user channel only).
#[derive(Debug, Clone)]
pub struct SnapshotRequest {
    /// New snapshot descriptor digest and staged objects.
    pub commit: SnapshotCommit,
}

/// Result of replacing the session's pinned tool snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotResponse {
    /// Digest of the newly pinned snapshot descriptor.
    pub snapshot_digest: String,
    /// Digest of the prior snapshot descriptor that was replaced.
    pub replaces: String,
    /// Total number of snapshot replacements performed in this session.
    pub replacement_count: u64,
}

/// How the session's tool manifest was located.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolOrigin {
    /// Resolved by name from installed tool roots (`--tool`).
    Installed,
    /// Resolved by project-relative path (`--manifest`).
    Manifest,
}

/// Provenance of the tool manifest used for a gate verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolProvenance {
    /// Whether the tool came from an installed name or a project-relative manifest path.
    pub origin: ToolOrigin,
    /// The installed tool name or project-relative manifest path.
    pub reference: String,
    /// Whether the session uses a pinned tool snapshot.
    pub snapshotted: bool,
    /// Digest of the active tool snapshot descriptor, if snapshotted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_digest: Option<String>,
    /// Whether the tool snapshot was replaced after initialization.
    pub snapshot_replaced: bool,
    /// Number of times the tool snapshot was replaced via `ata snapshot`.
    pub replacement_count: u64,
}

/// The new persistent configuration.
#[derive(Debug, Clone)]
pub struct InitResponse {
    /// The created session.
    pub session: Session,
}

/// The committed result of discovery.
#[derive(Debug, Clone)]
pub struct DiscoverResponse {
    /// Distinct discovered units with their sources, as committed.
    pub units: Vec<DiscoveredUnit>,
}

/// Select units to record.
#[derive(Debug, Clone)]
pub struct RecordRequest {
    /// The requested ids, or all discovered units when omitted.
    pub units: Option<Vec<String>>,
}

/// A newly committed baseline publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedUnit {
    /// Unit that was recorded.
    pub unit: String,
    /// Digest of its baseline set.
    pub baseline_digest: String,
}

/// A candidate staged for user approval instead of being published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUnit {
    /// Unit the candidate belongs to.
    pub unit: String,
    /// The `re-record` proposal to review.
    pub proposal: String,
    /// Digest of the staged candidate baseline set.
    pub candidate_digest: String,
}

/// The publications and staged candidates of one record operation.
#[derive(Debug, Clone)]
pub struct RecordResponse {
    /// Baselines published by one record event, in request order.
    pub recorded: Vec<RecordedUnit>,
    /// Candidates that need approval first, in request order.
    pub pending: Vec<PendingUnit>,
}

/// Select one discovered unit.
#[derive(Debug, Clone)]
pub struct UnitRequest {
    /// Unit id.
    pub unit: String,
}

/// The files the target lists for a unit; none are created.
#[derive(Debug, Clone)]
pub struct FilesResponse {
    /// Paths relative to the target workspace.
    pub files: Vec<String>,
}

/// Canonical baseline set exported for user inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineResponse {
    /// Digest of the canonical baseline text.
    pub baseline_digest: String,
    /// Canonical JSON baseline text.
    pub text: String,
}

impl From<&BaselineSet> for BaselineResponse {
    fn from(set: &BaselineSet) -> Self {
        let text = set.to_canonical();
        let baseline_digest = crate::json::digest(&text);
        Self {
            baseline_digest,
            text,
        }
    }
}

/// A diagnostic comparison of one target build; never a verdict.
#[derive(Debug, Clone)]
pub struct CompareResponse {
    /// Revision prepared and run.
    pub target_revision: String,
    /// The baseline set compared against, absent for purely baseline-free units.
    pub baseline_digest: Option<String>,
    /// The active approved contract, absent for the implicit all-preserve contract.
    pub contract_digest: Option<String>,
    /// Point-keyed comparison.
    pub comparison: CompareReport,
    /// Comparison settings in force and where they came from.
    pub comparison_in_force: ComparisonInForce,
    /// Number of compared error pairs checked by error kind only.
    pub errors_checked_by_kind_only: u64,
}

/// Submit a candidate migration contract for a unit (`set-contract`).
#[derive(Debug, Clone)]
pub struct ProposeContractRequest {
    /// The unit id.
    pub unit: String,
    /// The candidate contract document (JSON text).
    pub contract: String,
    /// Why the change is appropriate.
    pub reason: String,
}

/// Submit a candidate gate policy for a unit (`set-policy`).
#[derive(Debug, Clone)]
pub struct ProposePolicyRequest {
    /// The unit id.
    pub unit: String,
    /// The candidate gate policy document (JSON text).
    pub policy: String,
    /// Why the change is appropriate.
    pub reason: String,
}

/// Result of appending a proposal.
#[derive(Debug, Clone)]
pub struct ProposeResponse {
    /// The recorded proposal.
    pub proposal: Proposal,
}

/// Read a recorded proposal by id.
#[derive(Debug, Clone)]
pub struct ProposalRequest {
    /// Proposal id.
    pub proposal: String,
}

/// The exact proposal and what the user must review.
#[derive(Debug, Clone)]
pub struct ProposalResponse {
    /// The recorded proposal.
    pub proposal: Proposal,
    /// The reviewed digest to supply when deciding.
    pub proposal_digest: String,
    /// Review lines: diffs, flagged relaxations, untrusted or unavailable data.
    pub review: Vec<String>,
}

/// Decide on a proposal through the user channel.
#[derive(Debug, Clone)]
pub struct DecideRequest {
    /// Proposal id.
    pub proposal: String,
    /// Digest of the exact proposal reviewed by the user.
    pub proposal_digest: String,
    /// Approve if true; reject otherwise.
    pub approve: bool,
}

/// Result of appending a signed decision.
#[derive(Debug, Clone)]
pub struct DecideResponse {
    /// The signed decision.
    pub decision: Decision,
}

/// Runtime options controlling gate execution environment, mode, isolation, and copy-scan reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateOptions {
    /// Execution environment (`local` or `separate`).
    pub env: GateEnvironment,
    /// Verification mode (`default` or `strict`).
    pub mode: VerificationMode,
    /// Execution isolation metadata for the evidence report.
    pub isolation: ExecutionIsolation,
    /// Original paths unexpectedly present when running in `--env separate`.
    pub original_present_paths: Vec<String>,
    /// Optional copy-scan result to record in the evidence report.
    pub copy_scan: Option<CopyScanReport>,
}

impl Default for GateOptions {
    fn default() -> Self {
        Self {
            env: GateEnvironment::Local,
            mode: VerificationMode::Default,
            isolation: ExecutionIsolation::default(),
            original_present_paths: Vec::new(),
            copy_scan: None,
        }
    }
}

/// Result of reproducing a unit's baseline on the original side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReproduceResponse {
    /// The signed log line appended for this reproduction.
    pub event: LogEvent,
    /// Unit id.
    pub unit: String,
    /// Digest of the reproduced baseline set (`B0`).
    pub baseline_digest: String,
    /// Original revision verified during reproduction.
    pub original_revision: String,
    /// Digest of the staged original fingerprint set, if captured.
    pub fingerprints_digest: Option<String>,
    /// Digest of the staged original replay observation records.
    pub original_observations_digest: String,
}

/// Result of running and attesting the gate.
#[derive(Debug, Clone)]
pub struct GateResponse {
    /// The committed gate body, including outcome and reasons.
    pub event: GateEvent,
    /// The unit's source name.
    pub source: String,
    /// Provenance of the tool manifest used for this gate.
    pub tool: ToolProvenance,
    /// The comparison, when the gate reached it.
    pub comparison: Option<CompareReport>,
    /// Comparison settings in force and where they came from.
    pub comparison_in_force: ComparisonInForce,
    /// Number of compared error pairs checked by error kind only (visible + hidden arms).
    pub errors_checked_by_kind_only: u64,
    /// Exact behavioral matches across evaluated points.
    pub outputs_matched: u64,
    /// Total evaluated points across arms (excluding `excluded` and `not-run`).
    pub outputs_total: u64,
    /// Points not run due to driver timeout or earlier failure.
    pub outputs_not_run: u64,
    /// Honest independence verdict and concrete failing evidence, if any.
    pub independence: IndependenceSummary,
    /// Verification mode used for this gate (`default` or `strict`).
    pub mode: VerificationMode,
    /// Provenance of contract, policy, and checker defaults active for this gate.
    pub defaults: DefaultsProvenance,
}

/// Result of a user-authorized recovery.
#[derive(Debug, Clone)]
pub struct RecoverResponse {
    /// Why authority was lost.
    pub recovered: RecoveryReason,
}

/// Select a unit or the entire session for status computation.
#[derive(Debug, Clone)]
pub struct StatusRequest {
    /// `None` selects all discovered units.
    pub unit: Option<String>,
}

/// Computed migration progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitStatus {
    /// The unit is known from discovery only.
    Discovered,
    /// A baseline is committed, but there is no current gate pass.
    Recorded,
    /// The latest authentic gate passed and is still current.
    Verified,
    /// The unit's source is not supported by the session pin or target.
    NotSupported,
}

/// The current status and evidence for one unit.
#[derive(Debug, Clone)]
pub struct StatusEntry {
    /// Unit id.
    pub unit: String,
    /// Unit's source name.
    pub source: String,
    /// Current progress.
    pub status: UnitStatus,
    /// Why verification does not hold.
    pub reasons: Vec<String>,
    /// Proposal ids with decisions that cannot be authenticated.
    pub unauthenticated_decisions: Vec<String>,
    /// Digest of the active approved contract, if any.
    pub contract_digest: Option<String>,
    /// Digest of the active approved gate policy, if any.
    pub policy_digest: Option<String>,
}

/// Current progress, never persisted as state.
#[derive(Debug, Clone)]
pub struct StatusResponse {
    /// Unit status in discovery order.
    pub units: Vec<StatusEntry>,
}

/// Agent-facing progress with no gate diagnostics or evidence addresses.
#[derive(Debug, Clone)]
pub struct AgentUnitState {
    /// Discovered unit id.
    pub unit: String,
    /// Unit's source name.
    pub source: String,
    /// Current migration progress.
    pub status: UnitStatus,
    /// Sanitized reasons when not supported, blocked, or not yet verified.
    pub reasons: Vec<String>,
    /// A current proposal awaits a user decision.
    pub review: bool,
    /// Current pending proposal id awaiting a user decision, if any.
    pub pending_proposal: Option<String>,
    /// Whether forward progress requires a human/user action.
    pub requires_human: bool,
    /// Exact user-channel CLI command to unblock progress, if applicable.
    pub next_command: Option<String>,
    /// The latest authenticated gate outcome, if any; not a freshness claim.
    pub last_gate: Option<bool>,
}

/// Internal kernel-to-front-end projection of agent-facing progress and visible findings
/// read from one state snapshot (never serialized on the wire directly).
#[derive(Debug)]
pub struct AgentSnapshot {
    /// Projected unit progress.
    pub state: AgentUnitState,
    /// Fresh comparison or a sanitized error; absent before recording.
    pub comparison: Option<Result<CompareReport, ApiError>>,
}

/// Agent-facing pending re-record item without candidate baseline digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPendingUnit {
    /// Unit the candidate belongs to.
    pub unit: String,
    /// The `re-record` proposal id awaiting review.
    pub proposal: String,
}

/// Agent-facing record summary without evidence addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRecordResponse {
    /// Units whose baselines were published.
    pub recorded: Vec<String>,
    /// Units whose candidates await user approval.
    pub pending: Vec<AgentPendingUnit>,
}

/// Agent-facing proposal summary without contract digests or timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProposalSummary {
    /// Allocated proposal id.
    pub id: String,
    /// Proposal action (`set-contract` or `re-record`).
    pub action: Action,
}

/// Agent-facing gate outcome with safe, non-hidden reasons and human handoff guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentGateResponse {
    /// Whether the gate passed.
    pub passed: bool,
    /// Safe, non-hidden reasons explaining why the gate did not pass.
    pub reasons: Vec<String>,
    /// Whether resolving the gate failure requires a human/user action.
    pub requires_human: bool,
    /// Exact user-channel CLI command to unblock progress, if applicable.
    pub next_command: Option<String>,
}

/// Common API shared by the orchestrator and CLI without user decision authority.
/// Add pre-recorded sealed scenarios to a unit's private pool.
#[derive(Debug, Clone)]
pub struct SealRequest {
    /// Unit id.
    pub unit: String,
    /// Pre-recorded scenarios and their original observations.
    pub entries: Vec<SealedEntry>,
}

/// Summary of adding entries to a unit's sealed pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealResponse {
    /// Unit id.
    pub unit: String,
    /// Active baseline set digest (`B0`) the sealed pool is bound to.
    pub baseline_digest: String,
    /// Number of new sealed scenarios added.
    pub added: u64,
    /// Number of entries skipped because their scenario id was already known.
    pub skipped_duplicates: u64,
    /// Total unspent sealed scenarios remaining in the pool.
    pub remaining: u64,
}

/// Public metadata about a unit's active baseline and sealed pool for local fuzzer generation.
/// Never exposes unspent sealed scenario bodies or observations.
#[derive(Debug, Clone)]
pub struct SealedPoolInfo {
    /// Unit id.
    pub unit: String,
    /// Unit's declared source runtime name.
    pub source: String,
    /// Active baseline set digest (`B0`).
    pub baseline_digest: String,
    /// Original revision of `B0`.
    pub revision: String,
    /// Scenarios from `B0` (used as fuzzing seeds).
    pub scenarios: Vec<Scenario>,
    /// All known scenario ids (`B0 ∪ revealed ∪ unspent ∪ spent`) for deduplication.
    pub known_ids: BTreeSet<String>,
    /// Current number of unspent sealed scenarios remaining in the pool.
    pub remaining: u64,
}
