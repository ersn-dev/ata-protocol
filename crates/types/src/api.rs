//! The kernel API (ADR-022): one surface for the orchestrator, the CLI and MCP. Owned by the state slice.

mod error;
mod isolation;
mod message;

use crate::baseline::BaselineSet;
use crate::compare::CompareReport;
use crate::confidence::{ConfidenceRequest, ConfidenceResponse};

pub use crate::policy::{DefaultsProvenance, GateEnvironment, VerificationMode};
pub use error::{ApiError, ErrorCode};
pub use isolation::{
    CopyScanMatch, CopyScanMatchKind, CopyScanReport, CopyScanStatus, ExecutionIsolation,
    IsolationMethod,
};
pub use message::{
    AgentGateResponse, AgentPendingUnit, AgentProposalSummary, AgentRecordResponse, AgentSnapshot,
    AgentUnitState, BaselineResponse, CompareResponse, DecideRequest, DecideResponse,
    DiscoverResponse, FilesResponse, GateOptions, GateResponse, InitRequest, InitResponse,
    PendingUnit, ProposalRequest, ProposalResponse, ProposeContractRequest, ProposePolicyRequest,
    ProposeResponse, RecordRequest, RecordResponse, RecordedUnit, RecoverResponse,
    ReproduceResponse, SealRequest, SealResponse, SealedPoolInfo, SnapshotCommit, SnapshotRequest,
    SnapshotResponse, StatusEntry, StatusRequest, StatusResponse, ToolOrigin, ToolProvenance,
    UnitRequest, UnitStatus,
};

/// Common API shared by the orchestrator and CLI without user decision authority.
pub trait KernelApi {
    /// Start a new session.
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError>;
    /// Discover units and commit their ids.
    fn discover(&mut self) -> Result<DiscoverResponse, ApiError>;
    /// Record baselines; replacements and first publications after recovery are staged
    /// for approval and published by a later record that cites the approval.
    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError>;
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
    /// Compute deterministic ordinal confidence summaries from committed gate evidence.
    fn confidence(&mut self, request: ConfidenceRequest) -> Result<ConfidenceResponse, ApiError>;
}

/// Local user decision channel extending [`KernelApi`] with `decide`, `recover`,
/// `replace_snapshot`, `seal`, and `seal_info`.
pub trait UserDecisionApi: KernelApi {
    /// Append a signed decision after interactive user confirmation.
    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError>;
    /// Start a new trusted suffix after authority was lost.
    fn recover(&mut self) -> Result<RecoverResponse, ApiError>;
    /// Replace the session's pinned tool snapshot (local user channel only).
    fn replace_snapshot(&mut self, request: SnapshotRequest) -> Result<SnapshotResponse, ApiError>;
    /// Add pre-recorded sealed scenarios to a unit's private pool.
    fn seal(&mut self, request: SealRequest) -> Result<SealResponse, ApiError>;
    /// Inspect active baseline seeds and known scenario ids for local sealed pool generation.
    fn seal_info(&mut self, request: UnitRequest) -> Result<SealedPoolInfo, ApiError>;
}

/// Agent-restricted kernel operations returning sanitized errors and redacted projections.
pub trait AgentKernelApi {
    /// Discover units and commit their ids.
    fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError>;
    /// Record baselines for units and return redacted status.
    fn agent_record(&mut self, request: RecordRequest) -> Result<AgentRecordResponse, ApiError>;
    /// List the target files of a unit in the target workspace; creates none.
    fn agent_files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError>;
    /// Replay the current target and return the kernel's agent-facing comparison.
    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError>;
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
    /// Read deterministic ordinal confidence summaries obeying hidden publication rules.
    fn agent_confidence(
        &mut self,
        request: ConfidenceRequest,
    ) -> Result<ConfidenceResponse, ApiError>;
}
