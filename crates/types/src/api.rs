//! The kernel API (ADR-022): one surface for the orchestrator, the CLI and MCP. Owned by the state slice.

use std::fmt;

use crate::compare::CompareReport;
use crate::idl::Idl;
use crate::state::{Action, Decision, GateEvent, Proposal, RoleBinding, Session};
use crate::trace::Trace;

/// Stable error identifiers for all clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// Initialize the repository first.
    NoSession,
    /// A session already exists.
    AlreadyInitialized,
    /// This unit is not in the committed IDL.
    UnknownUnit,
    /// This unit has no committed recording.
    NotRecorded,
    /// The existing baseline needs an approved re-record.
    BaselineExists,
    /// The case has no current, unaccepted mismatch with an actual observation.
    NoMismatch,
    /// The plugin failed or returned invalid data.
    RoleFailure,
    /// Target role does not support an observation required by the trace.
    UnsupportedObservation,
    /// Repository state is malformed or disagrees with its commit event.
    InvalidStateFile,
    /// Local history or the requested baseline has not been authenticated.
    UnverifiableHistory,
    /// Another operation holds the repository lock.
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
            Self::BaselineExists => "baseline_exists",
            Self::NoMismatch => "no_mismatch",
            Self::RoleFailure => "role_failure",
            Self::UnsupportedObservation => "unsupported_observation",
            Self::InvalidStateFile => "invalid_state_file",
            Self::UnverifiableHistory => "unverifiable_history",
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

/// Set up a migration session.
#[derive(Debug, Clone)]
pub struct InitRequest {
    /// Source plugin and role.
    pub source: RoleBinding,
    /// Target plugin and role.
    pub target: RoleBinding,
    /// Repository-relative target workspace directory.
    pub out: String,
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
    /// Discovered interfaces.
    pub idl: Idl,
}

/// Select units to record.
#[derive(Debug, Clone)]
pub struct RecordRequest {
    /// The requested ids, or all discovered units when omitted.
    pub units: Option<Vec<String>>,
}

/// A newly committed recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedUnit {
    /// Unit that was recorded.
    pub unit: String,
    /// Digest of its committed trace.
    pub trace_hash: String,
}

/// The recordings committed by one operation.
#[derive(Debug, Clone)]
pub struct RecordResponse {
    /// Committed baselines in request order.
    pub recorded: Vec<RecordedUnit>,
}

/// Select one discovered unit.
#[derive(Debug, Clone)]
pub struct UnitRequest {
    /// Unit id.
    pub unit: String,
}

/// The files scaffolded by the target.
#[derive(Debug, Clone)]
pub struct ScaffoldResponse {
    /// Paths relative to the target workspace.
    pub files: Vec<String>,
}

/// Result of comparing one target build to a baseline, without attesting it.
#[derive(Debug, Clone)]
pub struct VerifyResponse {
    /// Revision prepared and run.
    pub target_revision: String,
    /// Comparison results.
    pub report: CompareReport,
    /// Whether the baseline came from locally authenticated history or a successful recovery gate.
    pub baseline_authenticated: bool,
}

/// Ask the user to accept a mismatch or allow replacing a baseline.
#[derive(Debug, Clone)]
pub struct ProposeRequest {
    /// Baseline unit id.
    pub unit: String,
    /// Requested action.
    pub action: Action,
    /// Required for `accept`; absent for `re-record`.
    pub case_id: Option<String>,
    /// Why the proposal is appropriate.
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

/// The exact proposal and digest to present for user review.
#[derive(Debug, Clone)]
pub struct ProposalResponse {
    /// The recorded proposal.
    pub proposal: Proposal,
    /// The reviewed digest to supply when deciding.
    pub proposal_digest: String,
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

/// Result of running and attesting the gate.
#[derive(Debug, Clone)]
pub struct GateResponse {
    /// The committed gate body, including outcome and reasons.
    pub event: GateEvent,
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
    /// Only a committed IDL exists.
    Discovered,
    /// A baseline is committed, but there is no current gate pass.
    Recorded,
    /// The latest authentic gate passed and is still current.
    Verified,
}

/// The current status and evidence for one unit.
#[derive(Debug, Clone)]
pub struct StatusEntry {
    /// Unit id.
    pub unit: String,
    /// Current progress.
    pub status: UnitStatus,
    /// Why verification does not hold.
    pub reasons: Vec<String>,
    /// Proposal ids with decisions that cannot be authenticated.
    pub unverifiable_decisions: Vec<String>,
}

/// Current progress, never persisted as state.
#[derive(Debug, Clone)]
pub struct StatusResponse {
    /// Unit status in IDL order.
    pub units: Vec<StatusEntry>,
}

/// Common API shared by the orchestrator, CLI and MCP.
pub trait KernelApi {
    /// Start a new session.
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError>;
    /// Discover units and commit the IDL.
    fn discover(&mut self) -> Result<DiscoverResponse, ApiError>;
    /// Record baselines, requiring approved re-records before replacing existing ones.
    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError>;
    /// Read the committed baseline trace without running a role or writing evidence.
    fn baseline(&mut self, request: UnitRequest) -> Result<Trace, ApiError>;
    /// Scaffold a unit in the target workspace.
    fn scaffold(&mut self, request: UnitRequest) -> Result<ScaffoldResponse, ApiError>;
    /// Build, run and compare without writing migration state.
    fn verify(&mut self, request: UnitRequest) -> Result<VerifyResponse, ApiError>;
    /// Append a proposal; the log signature is not user approval.
    fn propose(&mut self, request: ProposeRequest) -> Result<ProposeResponse, ApiError>;
    /// Read a proposal and its digest for review, without writing evidence.
    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError>;
    /// Append a signed decision. Only the user channel may call this, after interactive
    /// confirmation; MCP and the orchestrator must never expose or call it.
    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError>;
    /// Reproduce the baseline, verify the target, run checks and commit a signed result.
    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError>;
    /// Compute status from committed evidence and current role revisions.
    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError>;
}
