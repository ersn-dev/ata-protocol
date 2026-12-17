//! Agent API: the agent-restricted runtime handle (`AgentRuntime`) and its sanitized kernel operations.

use ata_kernel::{agent_gate_response, sanitize_agent_error};
use ata_types::{
    api::{
        AgentGateResponse, AgentKernelApi, AgentPendingUnit, AgentProposalSummary,
        AgentRecordResponse, AgentSnapshot, AgentUnitState, ApiError, DiscoverResponse,
        FilesResponse, ProposeContractRequest, RecordRequest, StatusRequest, UnitRequest,
    },
    compare::CompareReport,
    confidence::{ConfidenceRequest, ConfidenceResponse},
    json::serde_json::Value as Json,
};

use crate::Runtime;

/// Agent-restricted runtime handle exposing sanitized kernel operations and agent context.
pub struct AgentRuntime {
    pub(crate) runtime: Runtime,
}

impl AgentRuntime {
    /// Build the sanitized agent context and merge the tool's contribution.
    pub fn agent_context(&mut self, request: UnitRequest) -> Result<Json, ApiError> {
        self.runtime.context(request).map_err(sanitize_agent_error)
    }
}

impl AgentKernelApi for AgentRuntime {
    fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.runtime.discover().map_err(sanitize_agent_error)
    }

    fn agent_record(&mut self, request: RecordRequest) -> Result<AgentRecordResponse, ApiError> {
        let response = self.runtime.record(request).map_err(sanitize_agent_error)?;
        Ok(AgentRecordResponse {
            recorded: response
                .recorded
                .into_iter()
                .map(|entry| entry.unit)
                .collect(),
            pending: response
                .pending
                .into_iter()
                .map(|entry| AgentPendingUnit {
                    unit: entry.unit,
                    proposal: entry.proposal,
                })
                .collect(),
        })
    }

    fn agent_files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.runtime.files(request).map_err(sanitize_agent_error)
    }

    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        // Kernel-side hidden-scenario redaction stays inside `Kernel::agent_compare`.
        self.runtime.kernel.agent_compare(request)
    }

    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        // Kernel-side hidden-scenario redaction stays inside `Kernel::agent_snapshot`.
        self.runtime.kernel.agent_snapshot(request)
    }

    fn agent_propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        let proposal = self
            .runtime
            .propose_contract(request)
            .map_err(sanitize_agent_error)?
            .proposal;
        Ok(AgentProposalSummary {
            id: proposal.id,
            action: proposal.action,
        })
    }

    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        let gate = self
            .runtime
            .gate(request.unit)
            .map_err(sanitize_agent_error)?;
        Ok(agent_gate_response(&gate))
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        // Kernel-side status redaction and handoff classification stay inside `Kernel::agent_status`.
        self.runtime.kernel.agent_status(request)
    }

    fn agent_confidence(
        &mut self,
        request: ConfidenceRequest,
    ) -> Result<ConfidenceResponse, ApiError> {
        self.runtime
            .confidence(request)
            .map_err(sanitize_agent_error)
    }
}
