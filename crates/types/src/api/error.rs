//! `ErrorCode` and `ApiError`: the stable error identifiers shared by all clients.

use std::fmt;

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
    /// An agent operation must wait for a user decision on a current proposal.
    ReviewRequired,
    /// The named proposal does not exist.
    UnknownProposal,
    /// The stored proposal does not match the digest reviewed by the user.
    ProposalChanged,
    /// A signature-valid decision already exists for the proposal.
    AlreadyDecided,
    /// State or the local key could not be read or written.
    StorageFailure,
    /// The launcher or agent failed outside any kernel operation (reported by the CLI only).
    AgentFailure,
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
            Self::ReviewRequired => "review_required",
            Self::UnknownProposal => "unknown_proposal",
            Self::ProposalChanged => "proposal_changed",
            Self::AlreadyDecided => "already_decided",
            Self::StorageFailure => "storage_failure",
            Self::AgentFailure => "agent_failure",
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
