//! The kernel API (ADR-022): one surface for the CLI, MCP and custom workflows. Owned by the state slice.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::baseline::BaselineSet;
use crate::compare::{CompareReport, ComparisonInForce};
use crate::decisions::{AcceptedBy, DecisionMode, Decisions};
use crate::independence::{
    ArmAgreement, CheckerKindSummary, CopyScanSummary, IndependenceSummary, InputOrigins,
    SealedSummary,
};
pub use crate::policy::{DefaultsProvenance, GateEnvironment, VerificationMode};
use crate::scenario::Scenario;
use crate::sides::DiscoveredUnit;
use crate::state::{
    Action, Decision, GateEvent, LogEvent, Proposal, RecoveryReason, Session, StagedObject,
};

/// Stable error identifiers for all clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// Initialize the project first.
    NoSession,
    /// A session already exists.
    AlreadyInitialized,
    /// This unit is not in the latest trusted discovery.
    UnknownUnit,
    /// This unit has no committed recording.
    NotRecorded,
    /// The tool failed or returned invalid data.
    SideFailure,
    /// The target does not support an observation component the baseline declares.
    UnsupportedObservation,
    /// The unit's source is not supported by the session pin or target.
    UnsupportedSource,
    /// Project state is malformed or disagrees with its commit event.
    InvalidStateFile,
    /// Local history or the requested baseline has not been authenticated.
    UnauthenticatedHistory,
    /// Another operation holds the project lock.
    Locked,
    /// Request fields are inconsistent or invalid.
    InvalidRequest,
    /// The named proposal does not exist.
    UnknownProposal,
    /// The stored proposal does not match the digest reviewed by the user.
    ProposalChanged,
    /// A signature-valid decision already exists for the proposal.
    AlreadyDecided,
    /// State or the local key could not be read or written.
    StorageFailure,
}

impl ErrorCode {
    /// The language-independent identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::AlreadyInitialized => "already_initialized",
            Self::UnknownUnit => "unknown_unit",
            Self::NotRecorded => "not_recorded",
            Self::SideFailure => "side_failure",
            Self::UnsupportedObservation => "unsupported_observation",
            Self::UnsupportedSource => "unsupported_source",
            Self::InvalidStateFile => "invalid_state_file",
            Self::UnauthenticatedHistory => "unauthenticated_history",
            Self::Locked => "locked",
            Self::InvalidRequest => "invalid_request",
            Self::UnknownProposal => "unknown_proposal",
            Self::ProposalChanged => "proposal_changed",
            Self::AlreadyDecided => "already_decided",
            Self::StorageFailure => "storage_failure",
        }
    }
}

/// Machine-readable error with a human-readable explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// Stable error code.
    pub code: ErrorCode,
    /// What happened.
    pub message: String,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ApiError {}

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
    /// How many inputs an addition recorded; `None` for a first recording from the pool and for
    /// an approved replacement, which set a new root.
    pub added: Option<u64>,
    /// The approved replacement proposal that this publication consumed.
    pub proposal: Option<String>,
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
    /// What no longer matches the active baseline, and how to settle it without a decision.
    pub reason: String,
    /// The proposal of the unit that the user rejected last. Since then no decision mode accepts
    /// anything for the unit, so this one waits for the user.
    pub rejected_before: Option<String>,
}

/// The publications and staged candidates of one record operation.
#[derive(Debug, Clone)]
pub struct RecordResponse {
    /// Baselines published by one record event, in request order.
    pub recorded: Vec<RecordedUnit>,
    /// Candidates that need approval first, in request order.
    pub pending: Vec<PendingUnit>,
    /// Units whose active baseline was reproduced and has no new input, in request order.
    pub unchanged: Vec<String>,
    /// Units without any input to record, in request order.
    pub without_inputs: Vec<String>,
}

/// Inputs to add to one unit.
#[derive(Debug, Clone)]
pub struct UnitInputs {
    /// Unit id.
    pub unit: String,
    /// The inputs, in the order they are recorded.
    pub scenarios: Vec<Scenario>,
}

/// Add inputs to one or more distinct units without approval.
#[derive(Debug, Clone)]
pub struct AddInputsRequest {
    /// The inputs per unit.
    pub units: Vec<UnitInputs>,
}

/// The additions to one unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedInputs {
    /// Unit id.
    pub unit: String,
    /// Digest of the unit's active baseline set after the request.
    pub baseline_digest: String,
    /// Inputs recorded by this request; 0 when all were already known.
    pub added: u64,
    /// Inputs that were already recorded or revealed. Never says which of them are hidden.
    pub known: u64,
}

/// Result of adding inputs, in request order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddInputsResponse {
    /// The additions per unit.
    pub units: Vec<AddedInputs>,
}

/// Ask the user to remove recorded inputs (`remove-inputs`); they count until approval.
#[derive(Debug, Clone)]
pub struct ProposeRemovalRequest {
    /// The unit id.
    pub unit: String,
    /// The scenario ids to remove, in any order.
    pub scenario_ids: Vec<String>,
    /// Why they should not count.
    pub reason: String,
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
    /// The approval, when a decision mode accepted the proposal at once.
    pub decision: Option<Decision>,
    /// The proposal of the unit that the user rejected last. Since then no decision mode accepts
    /// anything for the unit, so this one waits for the user.
    pub rejected_before: Option<String>,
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

/// Set the project's decision mode (local user channel only).
#[derive(Debug, Clone, Copy)]
pub struct SetModeRequest {
    /// The mode in force from now on.
    pub mode: DecisionMode,
}

/// Result of setting the decision mode.
#[derive(Debug, Clone)]
pub struct SetModeResponse {
    /// The mode in force.
    pub mode: DecisionMode,
    /// Approvals of the waiting proposals that the mode covers, in log order.
    pub accepted: Vec<Decision>,
}

/// What setting a decision mode would accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WouldAcceptResponse {
    /// Ids of the waiting proposals, in the order in which the mode accepts them.
    pub proposals: Vec<String>,
}

/// How target execution was isolated from the original sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IsolationMethod {
    /// Target ran in an isolated temporary directory copy.
    TempDir,
    /// Gate ran in a separate environment without the original sources.
    Separate,
    /// No execution isolation was applied.
    #[default]
    None,
}

impl IsolationMethod {
    /// Wire string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TempDir => "temp-dir",
            Self::Separate => "separate",
            Self::None => "none",
        }
    }
}

/// Execution isolation metadata recorded in gate evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionIsolation {
    /// Isolation method used during target execution.
    pub method: IsolationMethod,
    /// Whether the absence of original source paths was verified.
    pub original_absent_checked: bool,
}

/// Outcome of copy-scanning target files against original fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyScanStatus {
    /// Scan ran and found no disallowed matches.
    Pass,
    /// Scan found disallowed matches or failed a required check.
    Fail,
    /// Scan did not run.
    NotRun,
    /// Scan is not applicable to this gate.
    NotApplicable,
}

impl CopyScanStatus {
    /// Wire string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotRun => "not-run",
            Self::NotApplicable => "not-applicable",
        }
    }
}

/// Kind of copy-scan match between target and original files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CopyScanMatchKind {
    /// A long contiguous matching run.
    Contiguous,
    /// Multiple matching fingerprint windows.
    Windows,
}

impl CopyScanMatchKind {
    /// Wire string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Contiguous => "contiguous",
            Self::Windows => "windows",
        }
    }
}

/// One copy-scan match between a target file and an original file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyScanMatch {
    /// Path of the matched target file.
    pub target_path: String,
    /// Path of the matched original file.
    pub original_path: String,
    /// Excerpt of the matched content.
    pub snippet: String,
    /// Kind of match detected.
    pub kind: CopyScanMatchKind,
}

/// Result of copy-scanning target files for copied original code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyScanReport {
    /// Scan status.
    pub status: CopyScanStatus,
    /// Digest of the original fingerprint set used, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprints_digest: Option<String>,
    /// Human-readable reason when failed, not run, or not applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Detected matches, omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<CopyScanMatch>,
    /// Target files too small to fingerprint, omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub too_small_files: Vec<String>,
}

/// Runtime options controlling gate execution environment, mode, isolation, and copy-scan reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateOptions {
    /// Execution environment (`local` or `separate`).
    pub env: GateEnvironment,
    /// Verification mode (`default` or `strict`).
    pub mode: VerificationMode,
    /// Force a new run even when nothing bound changed since the latest trusted gate.
    pub again: bool,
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
            again: false,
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
    /// Why no sealed input is stored for a gate without the original, although the policy
    /// wants some. It says nothing about how many are stored.
    pub sealed_unavailable: Option<String>,
}

/// Result of running and attesting the gate.
#[derive(Debug, Clone)]
pub struct GateResponse {
    /// The committed gate body, including outcome and reasons.
    pub event: GateEvent,
    /// Whether this response came from the latest unchanged trusted gate without re-running.
    pub cached: bool,
    /// Whether `--again` was refused on the agent channel under `ask` mode, returning the cached answer.
    pub rerun_refused: bool,
    /// Total trusted gate runs recorded for this unit in the trusted log suffix.
    pub runs: u64,
    /// Total trusted forced (`--again`) gate runs recorded for this unit.
    pub forced_runs: u64,
    /// Timestamps of refused `--again` attempts under `ask` mode in the trusted log suffix.
    pub rerun_refused_at: Vec<String>,
    /// The unit's source name.
    pub source: String,
    /// Provenance of the tool manifest used for this gate.
    pub tool: ToolProvenance,
    /// The visible arm comparison, when the gate reached it.
    pub comparison: Option<CompareReport>,
    /// The revealed sealed arm comparison, when Phase 2 ran.
    pub sealed_comparison: Option<CompareReport>,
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
    /// Sealed scenario layer summary.
    pub sealed: SealedSummary,
    /// Execution isolation metadata recorded by this gate.
    pub execution_isolation: ExecutionIsolation,
    /// Copy-scan layer summary recorded by this gate.
    pub copy_scan: CopyScanSummary,
    /// Configured checker results grouped by kind.
    pub checkers: Vec<CheckerKindSummary>,
    /// Per-arm output agreement (hidden arm exposes counts only).
    pub arms: Vec<ArmAgreement>,
    /// Where the unit's compared inputs came from.
    pub input_origins: InputOrigins,
    /// Verification mode used for this gate (`default` or `strict`).
    pub mode: VerificationMode,
    /// Provenance of contract, policy, and checker defaults active for this gate.
    pub defaults: DefaultsProvenance,
    /// Who accepted what the report shows, and what waits for a decision.
    pub decisions: Decisions,
    /// The part of the counted differences that lies in the hidden arm, if there is one.
    pub hidden_differences: Option<BTreeMap<AcceptedBy, u64>>,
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
    /// Who accepted what for the unit, and what waits for a decision.
    pub decisions: Decisions,
}

/// Current progress, never persisted as state.
#[derive(Debug, Clone)]
pub struct StatusResponse {
    /// Unit status in discovery order.
    pub units: Vec<StatusEntry>,
    /// Provenance of the session's tool manifest and snapshot replacements.
    pub tool: ToolProvenance,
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
    /// Who accepted what for the unit, and what waits for a decision; nothing hidden.
    pub decisions: Decisions,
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
    /// What no longer matches the active baseline, and how to settle it without a decision.
    pub reason: String,
    /// The proposal of the unit that the user rejected last. Since then no decision mode accepts
    /// anything for the unit, so this one waits for the user.
    pub rejected_before: Option<String>,
}

/// Agent-facing publication of one unit's baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRecordedUnit {
    /// Unit that was recorded.
    pub unit: String,
    /// The replacement proposal that took effect with it, if any.
    pub proposal: Option<String>,
}

/// Agent-facing record summary without evidence addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRecordResponse {
    /// Units whose baselines were published.
    pub recorded: Vec<AgentRecordedUnit>,
    /// Units whose candidates await user approval.
    pub pending: Vec<AgentPendingUnit>,
    /// Units whose active baseline was reproduced and has no new input.
    pub unchanged: Vec<String>,
    /// Units without any input to record.
    pub without_inputs: Vec<String>,
}

impl From<RecordResponse> for AgentRecordResponse {
    fn from(response: RecordResponse) -> Self {
        let recorded = response.recorded.into_iter();
        let pending = response.pending.into_iter();
        Self {
            recorded: recorded
                .map(|entry| AgentRecordedUnit {
                    unit: entry.unit,
                    proposal: entry.proposal,
                })
                .collect(),
            pending: pending
                .map(|entry| AgentPendingUnit {
                    unit: entry.unit,
                    proposal: entry.proposal,
                    reason: entry.reason,
                    rejected_before: entry.rejected_before,
                })
                .collect(),
            unchanged: response.unchanged,
            without_inputs: response.without_inputs,
        }
    }
}

/// Agent-facing additions to one unit, without evidence addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAddedInputs {
    /// Unit id.
    pub unit: String,
    /// Inputs recorded by this request.
    pub added: u64,
    /// Inputs that were already recorded or revealed.
    pub known: u64,
}

/// Agent-facing proposal summary without contract digests or timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProposalSummary {
    /// Allocated proposal id.
    pub id: String,
    /// Proposal action.
    pub action: Action,
    /// The decision mode under which it took effect at once; `None` while it waits.
    pub mode: Option<DecisionMode>,
    /// The proposal of the unit that the user rejected last. Since then no decision mode accepts
    /// anything for the unit, so this one waits for the user.
    pub rejected_before: Option<String>,
}

impl From<ProposeResponse> for AgentProposalSummary {
    fn from(response: ProposeResponse) -> Self {
        Self {
            id: response.proposal.id,
            action: response.proposal.action,
            mode: response.decision.and_then(|decision| decision.mode),
            rejected_before: response.rejected_before,
        }
    }
}

/// Agent-facing gate outcome with safe, non-hidden reasons and human handoff guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentGateResponse {
    /// Whether the gate passed.
    pub passed: bool,
    /// Whether this response came from the latest unchanged trusted gate without re-running.
    pub cached: bool,
    /// Whether `--again` was refused under `ask` mode, returning the cached answer.
    pub rerun_refused: bool,
    /// Total trusted gate runs recorded for this unit in the trusted log suffix.
    pub runs: u64,
    /// Total trusted forced (`--again`) gate runs recorded for this unit.
    pub forced_runs: u64,
    /// Timestamps of refused `--again` attempts under `ask` mode in the trusted log suffix.
    pub rerun_refused_at: Vec<String>,
    /// Exact behavioral matches across evaluated points.
    pub outputs_matched: u64,
    /// Total evaluated points across arms (excluding `excluded` and `not-run`).
    pub outputs_total: u64,
    /// Points not run due to driver timeout or earlier failure.
    pub outputs_not_run: u64,
    /// Honest independence verdict and concrete failing evidence, if any.
    pub independence: IndependenceSummary,
    /// Agent-safe sealed scenario layer summary.
    pub sealed: SealedSummary,
    /// Safe, non-hidden reasons explaining why the gate did not pass.
    pub reasons: Vec<String>,
    /// Whether resolving the gate failure requires a human/user action.
    pub requires_human: bool,
    /// Exact user-channel CLI command to unblock progress, if applicable.
    pub next_command: Option<String>,
    /// Who accepted what the gate shows, without the differences of the hidden arm.
    pub decisions: Decisions,
    /// Whether a hidden arm was left out of `decisions`.
    pub hidden_not_counted: bool,
}

/// Common API shared by every caller without user decision authority.
pub trait KernelApi {
    /// Start a new session.
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError>;
    /// Discover units and commit their ids.
    fn discover(&mut self) -> Result<DiscoverResponse, ApiError>;
    /// Record baselines; replacements and first publications after recovery are staged
    /// for approval and published by a later record that cites the approval. A recording that
    /// keeps the active baseline extends it with new pool inputs or publishes nothing.
    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError>;
    /// Record only the new inputs of the request and extend each baseline, without approval.
    /// All or nothing.
    fn add_inputs(&mut self, request: AddInputsRequest) -> Result<AddInputsResponse, ApiError>;
    /// Ask the user to remove recorded inputs; nothing waits for the decision.
    fn propose_removal(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<ProposeResponse, ApiError>;
    /// Read the trusted baseline set without running a side or writing evidence.
    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError>;
    /// List the target files of a unit in the target workspace; creates none.
    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError>;
    /// Build, run and compare without writing migration state.
    fn compare(&mut self, request: UnitRequest) -> Result<CompareResponse, ApiError>;
    /// Submit a candidate contract; the log signature is not user approval.
    fn propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<ProposeResponse, ApiError>;
    /// Submit a candidate gate policy; the log signature is not user approval.
    fn propose_policy(
        &mut self,
        request: ProposePolicyRequest,
    ) -> Result<ProposeResponse, ApiError>;
    /// Read a proposal and its digest for review, without writing evidence.
    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError>;
    /// Reproduce the baseline, verify the target, run checks and commit a signed result.
    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError>;
    /// Compute status from committed evidence and current side revisions.
    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError>;
}

/// Local user decision channel extending [`KernelApi`] with `decide`, `would_accept`, `set_mode`,
/// `recover` and `replace_snapshot`.
pub trait UserDecisionApi: KernelApi {
    /// Append a signed decision after interactive user confirmation.
    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError>;
    /// List exactly the waiting proposals that `set_mode` accepts for the same request, without
    /// changing anything.
    fn would_accept(&mut self, request: SetModeRequest) -> Result<WouldAcceptResponse, ApiError>;
    /// Set who decides proposals, and accept the waiting ones the mode covers, after
    /// interactive user confirmation.
    fn set_mode(&mut self, request: SetModeRequest) -> Result<SetModeResponse, ApiError>;
    /// Start a new trusted suffix after authority was lost.
    fn recover(&mut self) -> Result<RecoverResponse, ApiError>;
    /// Replace the session's pinned tool snapshot (local user channel only).
    fn replace_snapshot(&mut self, request: SnapshotRequest) -> Result<SnapshotResponse, ApiError>;
}

/// The recorded inputs of a unit that an agent may see.
#[derive(Debug, Clone)]
pub struct AgentInputs {
    /// Recorded and revealed inputs outside the hidden partition, in recording order.
    pub scenarios: Vec<Scenario>,
    /// Whether the policy hides inputs and no gate has chosen them yet. None is listed then.
    pub undrawn: bool,
}

/// Agent-restricted kernel operations returning sanitized errors and redacted projections.
pub trait AgentKernelApi {
    /// Discover units and commit their ids.
    fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError>;
    /// Record baselines for units and return redacted status.
    fn agent_record(&mut self, request: RecordRequest) -> Result<AgentRecordResponse, ApiError>;
    /// Record only the new inputs of the request, without approval.
    fn agent_add_inputs(
        &mut self,
        request: AddInputsRequest,
    ) -> Result<Vec<AgentAddedInputs>, ApiError>;
    /// Ask the user to remove recorded inputs and return redacted proposal metadata.
    fn agent_propose_removal(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<AgentProposalSummary, ApiError>;
    /// List the target files of a unit in the target workspace; creates none.
    fn agent_files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError>;
    /// Replay the current target and return the kernel's agent-facing comparison.
    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError>;
    /// List the recorded inputs that `agent_compare` shows results for. Runs nothing.
    fn agent_inputs(&mut self, request: UnitRequest) -> Result<AgentInputs, ApiError>;
    /// Read progress and visible findings from the same project transaction.
    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError>;
    /// Submit a candidate contract and return redacted proposal metadata.
    fn agent_propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<AgentProposalSummary, ApiError>;
    /// Run the verification gate and return only the pass/fail verdict.
    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError>;
    /// Read the kernel's agent-facing unit status without private diagnostics.
    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError>;
}
