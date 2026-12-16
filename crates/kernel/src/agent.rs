use std::collections::BTreeSet;

use ata_types::api::{
    AgentGateResponse, AgentKernelApi, AgentPendingUnit, AgentProposalSummary, AgentRecordResponse,
    AgentSnapshot, AgentUnitState, ApiError, DiscoverResponse, ErrorCode, FilesResponse, KernelApi,
    ProposeContractRequest, RecordRequest, StatusRequest, UnitRequest, UnitStatus,
};
use ata_types::compare::CompareReport;
use ata_types::confidence::{ConfidenceRequest, ConfidenceResponse};
use ata_types::sides::DiscoveredUnit;

use crate::context::Context;
use crate::{Kernel, error};

impl Kernel {
    /// Bind this kernel client to the agent channel for subsequent requests.
    pub fn restrict_to_agent(&mut self) {
        self.agent_channel = true;
    }

    fn as_agent<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let prev = self.agent_channel;
        self.agent_channel = true;
        let result = f(self);
        self.agent_channel = prev;
        result.map_err(sanitize_agent_error)
    }

    pub(super) fn require_agent_work(
        &self,
        ctx: &Context,
        selected: impl Fn(&str) -> bool,
    ) -> Result<(), ApiError> {
        if self.agent_channel && ctx.ledger.pending_units().any(selected) {
            return Err(error(
                ErrorCode::ReviewRequired,
                "a current proposal awaits a user decision",
            ));
        }
        Ok(())
    }

    pub(super) fn require_user(&self) -> Result<(), ApiError> {
        if self.agent_channel {
            return Err(error(ErrorCode::InvalidRequest, "requires a user decision"));
        }
        Ok(())
    }

    fn agent_state(&mut self, ctx: &Context, unit: DiscoveredUnit) -> AgentUnitState {
        let mut unsupported_reasons = Vec::new();
        let status = if let Some(reason) = self.unsupported_reason(&ctx.session, &unit) {
            unsupported_reasons.push(reason);
            UnitStatus::NotSupported
        } else {
            self.unit_status(ctx, &unit, None)
        };
        AgentUnitState {
            status,
            reasons: unsupported_reasons,
            review: ctx.ledger.pending_units().any(|pending| pending == unit.id),
            last_gate: ctx.ledger.gate(&unit.id).map(|(_, gate)| gate.passed),
            unit: unit.id,
            source: unit.source,
        }
    }

    fn agent_compare_in(
        &mut self,
        ctx: &Context,
        unit: &DiscoveredUnit,
    ) -> Result<CompareReport, ApiError> {
        let ((), mut report, _, _) = self
            .compare_in(ctx, unit, true, |_, _, _| ())
            .map_err(sanitize_agent_error)?;
        report.failures.clear();
        report.warnings.clear();
        if !report.unexpected.is_empty() {
            // Unexpected locations are received identifiers, not necessarily in the plan.
            let mut visible = BTreeSet::new();
            for point in &report.points {
                visible.insert((point.scenario_id.as_str(), None));
                visible.insert((point.scenario_id.as_str(), Some(point.point.as_str())));
            }
            for entry in &mut report.unexpected {
                let scenario = entry.scenario_id.as_str();
                if !visible.contains(&(scenario, entry.point.as_deref())) {
                    if !visible.contains(&(scenario, None)) {
                        entry.scenario_id.clear();
                    }
                    entry.point = None;
                }
            }
        }
        Ok(report)
    }
}

impl AgentKernelApi for Kernel {
    fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        self.as_agent(Kernel::discover)
    }

    fn agent_record(&mut self, request: RecordRequest) -> Result<AgentRecordResponse, ApiError> {
        let response = self.as_agent(|kernel| kernel.record(request))?;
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
        self.as_agent(|kernel| kernel.files(request))
    }

    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let discovered = ctx.unit(&request.unit)?;
            kernel.require_supported(&ctx.session, &discovered)?;
            kernel.require_agent_work(&ctx, |unit| unit == discovered.id)?;
            kernel.agent_compare_in(&ctx, &discovered)
        })
    }

    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let discovered = ctx.unit(&request.unit)?;
            let state = kernel.agent_state(&ctx, discovered.clone());
            let comparison = (state.status != UnitStatus::NotSupported
                && (state.status != UnitStatus::Discovered
                    || ctx.is_baseline_free_eligible(&state.unit)))
            .then(|| kernel.agent_compare_in(&ctx, &discovered));
            Ok(AgentSnapshot { state, comparison })
        })
    }

    fn agent_propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        let proposal = self
            .as_agent(|kernel| kernel.propose_contract(request))?
            .proposal;
        Ok(AgentProposalSummary {
            id: proposal.id,
            action: proposal.action,
        })
    }

    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        let gate = self.as_agent(|kernel| kernel.gate(request))?;
        Ok(AgentGateResponse {
            passed: gate.event.passed,
        })
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let units = ctx.status_units(request)?;
            Ok(units
                .into_iter()
                .map(|unit| kernel.agent_state(&ctx, unit))
                .collect())
        })
    }

    fn agent_confidence(
        &mut self,
        request: ConfidenceRequest,
    ) -> Result<ConfidenceResponse, ApiError> {
        self.as_agent(|kernel| kernel.confidence(request))
    }
}

/// Redact raw diagnostic, path, or evidence details from an error returned to an agent client.
pub fn sanitize_agent_error(err: ApiError) -> ApiError {
    let message = match err.code {
        ErrorCode::NoSession => "Initialize a migration session first.",
        ErrorCode::AlreadyInitialized => "The migration session already exists.",
        ErrorCode::UnknownUnit => "The unit has not been discovered.",
        ErrorCode::NotRecorded => "The unit does not have a trusted recording.",
        ErrorCode::SideFailure => "A tool operation failed. See the user-facing ATA diagnostics.",
        ErrorCode::UnsupportedObservation => {
            "The tool cannot produce an observation the recording requires."
        }
        ErrorCode::UnsupportedSource => {
            "The unit's source is not supported by this session or target."
        }
        ErrorCode::InvalidStateFile => "The migration state is inconsistent.",
        ErrorCode::UnauthenticatedHistory => "The migration history cannot be authenticated.",
        ErrorCode::Locked => "Another operation holds the project lock.",
        ErrorCode::InvalidRequest => "The migration operation rejected the request.",
        ErrorCode::ReviewRequired => {
            "A proposal awaits a user decision. Only ata_context, ata_status and ata_propose_contract are available in review."
        }
        ErrorCode::UnknownProposal => "The proposal does not exist.",
        ErrorCode::ProposalChanged => "The proposal changed.",
        ErrorCode::AlreadyDecided => "The proposal already has a decision.",
        ErrorCode::StorageFailure => "ATA could not read or write the migration state.",
        ErrorCode::AgentFailure => "The launcher or agent failed.",
    };
    error(err.code, message)
}
