//! Agent channel: the `AgentKernelApi` projection, and redaction of hidden
//! data from agent-facing responses and errors.

use std::collections::BTreeSet;

use ata_types::api::{
    AddInputsRequest, AgentAddedInputs, AgentGateResponse, AgentInputs, AgentKernelApi,
    AgentProposalSummary, AgentRecordResponse, AgentSnapshot, AgentUnitState, ApiError,
    DiscoverResponse, ErrorCode, FilesResponse, GateOptions, GateResponse, KernelApi,
    ProposeContractRequest, ProposeRemovalRequest, RecordRequest, StatusRequest, UnitRequest,
    UnitStatus,
};
use ata_types::compare::CompareReport;
use ata_types::scenario::is_name;
use ata_types::sides::DiscoveredUnit;

use crate::context::Context;
use crate::gate::ALL_TRIED;
use crate::independence::redact_facts;
use crate::reproduce::AgentHidden;
use crate::{Kernel, error, unauthenticated_history};

/// The agent's way out when the original is not the recorded one: no gate can pass until the
/// original is restored or the user approves the change.
const ORIGINAL_CHANGED: &str = "the original changed since it was recorded; restoring it settles this, or, if the change is wanted, record the unit: the new baseline waits for the user while other work goes on";

impl Kernel {
    /// Bind this kernel client to the agent channel for subsequent requests.
    pub fn restrict_to_agent(&mut self) {
        self.agent_channel = true;
    }

    /// Run the verification gate on the agent channel with explicit gate options.
    pub fn agent_gate_with_options(
        &mut self,
        unit: String,
        options: GateOptions,
    ) -> Result<AgentGateResponse, ApiError> {
        self.as_agent(|k| k.gate_with_options(unit, options))
            .map(|g| agent_gate_response(&g))
    }

    fn on_agent_channel<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let prev = self.agent_channel;
        self.agent_channel = true;
        let result = f(self);
        self.agent_channel = prev;
        result
    }

    fn as_agent<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        self.on_agent_channel(f).map_err(sanitize_agent_error)
    }

    pub(super) fn require_user(&self) -> Result<(), ApiError> {
        if self.agent_channel {
            return Err(error(ErrorCode::InvalidRequest, "requires a user decision"));
        }
        Ok(())
    }

    fn agent_state(
        &mut self,
        ctx: &Context,
        unit: DiscoveredUnit,
    ) -> Result<AgentUnitState, ApiError> {
        let decisions = self.decisions(ctx, &unit)?;
        let mut raw_reasons = Vec::new();
        let status = if let Some(reason) = self.unsupported_reason(&ctx.session, &unit) {
            raw_reasons.push(reason);
            UnitStatus::NotSupported
        } else {
            self.unit_status(ctx, &unit, Some(&mut raw_reasons))
        };
        let (reasons, requires_human, next_command) =
            classify_agent_reasons(&unit.id, &raw_reasons);
        Ok(AgentUnitState {
            status,
            reasons,
            decisions,
            requires_human,
            next_command,
            last_gate: ctx.ledger.gate(&unit.id).map(|(_, gate)| gate.passed),
            unit: unit.id,
            source: unit.source,
        })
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
        let response = self
            .on_agent_channel(|kernel| kernel.record(request))
            .map_err(sanitize_recording_error)?;
        Ok(response.into())
    }

    fn agent_add_inputs(
        &mut self,
        request: AddInputsRequest,
    ) -> Result<Vec<AgentAddedInputs>, ApiError> {
        let response = self
            .on_agent_channel(|kernel| kernel.add_inputs(request))
            .map_err(sanitize_recording_error)?;
        Ok(response
            .units
            .into_iter()
            .map(|entry| AgentAddedInputs {
                unit: entry.unit,
                added: entry.added,
                known: entry.known,
            })
            .collect())
    }

    fn agent_propose_removal(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<AgentProposalSummary, ApiError> {
        let response = self
            .on_agent_channel(|kernel| kernel.propose_removal(request))
            .map_err(sanitize_recording_error)?;
        Ok(response.into())
    }

    fn agent_files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        self.as_agent(|kernel| kernel.files(request))
    }

    fn agent_compare(&mut self, request: UnitRequest) -> Result<CompareReport, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let discovered = ctx.unit(&request.unit)?;
            kernel.require_supported(&ctx.session, &discovered)?;
            kernel.agent_compare_in(&ctx, &discovered)
        })
    }

    fn agent_inputs(&mut self, request: UnitRequest) -> Result<AgentInputs, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let discovered = ctx.unit(&request.unit)?;
            kernel.require_supported(&ctx.session, &discovered)?;
            let Some(baseline) = ctx.active_baseline(&discovered.id)? else {
                if ctx.awaits_recovery(&discovered.id) {
                    return Err(unauthenticated_history());
                }
                return Ok(AgentInputs {
                    scenarios: Vec::new(),
                    undrawn: false,
                });
            };
            let (contract, ..) = kernel.contract_in_force(&ctx, &discovered)?;
            let hidden = kernel.agent_hidden(&ctx, &discovered, Some(&baseline), &contract)?;
            let mut scenarios = baseline.effective().scenarios;
            match &hidden {
                AgentHidden::None => {}
                AgentHidden::Partitioned(ids) => {
                    scenarios.retain(|scenario| !ids.contains(&scenario.scenario_id));
                }
                AgentHidden::Unpartitioned => scenarios.clear(),
            }
            Ok(AgentInputs {
                scenarios,
                undrawn: matches!(hidden, AgentHidden::Unpartitioned),
            })
        })
    }

    fn agent_snapshot(&mut self, request: UnitRequest) -> Result<AgentSnapshot, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let discovered = ctx.unit(&request.unit)?;
            let state = kernel.agent_state(&ctx, discovered.clone())?;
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
        let response = self.as_agent(|kernel| kernel.propose_contract(request))?;
        Ok(response.into())
    }

    fn agent_gate(&mut self, request: UnitRequest) -> Result<AgentGateResponse, ApiError> {
        let gate = self.as_agent(|kernel| kernel.gate(request))?;
        Ok(agent_gate_response(&gate))
    }

    fn agent_status(&mut self, request: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
        self.as_agent(|kernel| {
            let ctx = kernel.open()?;
            let units = ctx.status_units(request)?;
            units
                .into_iter()
                .map(|unit| kernel.agent_state(&ctx, unit))
                .collect()
        })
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
        ErrorCode::UnknownProposal => "The proposal does not exist.",
        ErrorCode::ProposalChanged => "The proposal changed.",
        ErrorCode::AlreadyDecided => "The proposal already has a decision.",
        ErrorCode::StorageFailure => "ATA could not read or write the migration state.",
    };
    error(err.code, message)
}

/// Redact an error from `record`, `add_inputs` or `propose_removal` for an agent. The kernel
/// writes their refusals from the request and public history, so they stay readable: they name
/// the unit, inputs or proposal concerned and say what to do.
pub fn sanitize_recording_error(err: ApiError) -> ApiError {
    match err.code {
        ErrorCode::InvalidRequest | ErrorCode::UnsupportedObservation => err,
        _ => sanitize_agent_error(err),
    }
}

/// Project a full gate response into an agent-facing gate verdict with safe, non-hidden reasons
/// and human handoff guidance.
pub fn agent_gate_response(gate: &GateResponse) -> AgentGateResponse {
    let mut decisions = gate.decisions.clone();
    if let (Some(all), Some(hidden)) = (&mut decisions.differences, &gate.hidden_differences) {
        for (by, count) in hidden {
            if let Some(total) = all.get_mut(by) {
                *total -= count;
            }
        }
        all.retain(|_, count| *count > 0);
    }
    let mut independence = gate.independence.clone();
    redact_facts(
        &gate.event.unit,
        &mut independence,
        gate.sealed.reason.as_deref(),
    );
    let mut sealed = gate.sealed.clone();
    if let Some(reason) = &mut sealed.reason {
        *reason = agent_reason(&gate.event.unit, reason);
    }
    if sealed.status == "unavailable" {
        sealed.batches.clear();
    }
    let (reasons, requires_human, next_command) =
        classify_agent_reasons(&gate.event.unit, &gate.event.reasons);
    AgentGateResponse {
        passed: gate.event.passed,
        cached: gate.cached,
        rerun_refused: gate.rerun_refused,
        runs: gate.runs,
        forced_runs: gate.forced_runs,
        rerun_refused_at: gate.rerun_refused_at.clone(),
        outputs_matched: gate.outputs_matched,
        outputs_total: gate.outputs_total,
        outputs_not_run: gate.outputs_not_run,
        independence,
        sealed,
        reasons,
        requires_human,
        next_command,
        decisions,
        hidden_not_counted: gate.hidden_differences.is_some(),
    }
}

fn classify_agent_reasons(
    unit: &str,
    raw_reasons: &[String],
) -> (Vec<String>, bool, Option<String>) {
    let mut reasons = Vec::new();
    let mut requires_human = false;
    let mut next_command: Option<String> = None;

    let mut push_reason = |msg: String| {
        if !reasons.contains(&msg) {
            reasons.push(msg);
        }
    };

    for raw in raw_reasons {
        let (safe, human, cmd) = classify_one_reason(unit, raw);
        push_reason(safe);
        if human {
            requires_human = true;
            if next_command.is_none() {
                next_command = cmd;
            }
        }
    }

    (reasons, requires_human, next_command)
}

/// One reason of a gate report as an agent may read it.
pub(crate) fn agent_reason(unit: &str, raw: &str) -> String {
    classify_one_reason(unit, raw).0
}

fn classify_one_reason(unit: &str, raw: &str) -> (String, bool, Option<String>) {
    // 1. Unauthenticated history / recovery needed.
    if raw.starts_with("unauthenticated history:") {
        return (raw.to_owned(), true, Some("ata recover".into()));
    }
    if raw.starts_with("historical baseline is unauthenticated")
        || raw.starts_with("historical contract")
        || raw.starts_with("historical policy")
    {
        return (
            "migration history is unauthenticated; recovery is required".into(),
            true,
            Some("ata recover".into()),
        );
    }

    // 2. Baseline-free confirmation after recovery.
    if raw == "baseline-free verification requires explicit confirmation after recovery" {
        return (
            raw.to_owned(),
            true,
            Some(format!("ata start --again --part {unit}")),
        );
    }

    // 3. Stale original revision: the agent can restore or record it, so it never waits.
    if matches!(
        raw,
        "stale original revision"
            | "original revision changed during gate"
            | "original revision changed during baseline reproduction"
    ) {
        return (ORIGINAL_CHANGED.to_owned(), false, None);
    }

    // 4. Too few sealed inputs, or none (never the counts, which could help to guess them).
    let sealed = raw
        .strip_prefix("gate policy requires sealed inputs, but ")
        .unwrap_or(raw);
    if sealed.starts_with("too few sealed inputs could be made") {
        return (
            "too few sealed inputs could be made from the recorded ones; add inputs that the original answers in the same way every time".into(),
            false,
            None,
        );
    }
    if sealed.starts_with("too few sealed inputs are stored")
        || sealed.starts_with("no sealed input is stored")
        || sealed.starts_with("no recorded input")
        || sealed == ALL_TRIED
    {
        let reproduce = raw.contains("`ata reproduce`");
        return (
            raw.to_owned(),
            reproduce,
            reproduce.then(|| format!("ata reproduce {unit}")),
        );
    }

    // 5. Copy-scan failure (never leak raw paths or snippets).
    if raw.starts_with("copy scan detected match") {
        return (
            "copy scan detected a disallowed match against original source".into(),
            true,
            Some(format!(
                "ata propose {unit} --policy <POLICY_FILE> --reason \"allow justified copy_scan.ignore\""
            )),
        );
    }
    if raw.starts_with("copy scan failed") {
        return (
            "copy scan failed".into(),
            true,
            Some(format!(
                "ata propose {unit} --policy <POLICY_FILE> --reason \"allow justified copy_scan.ignore\""
            )),
        );
    }

    // 6. Policy requires --env separate / original sources present in separate env.
    if raw == "gate policy requires --env separate" {
        return (
            raw.to_owned(),
            true,
            Some(format!("ata gate {unit} --env separate")),
        );
    }
    if raw.starts_with("original sources are present in separate gate environment") {
        return (
            "original sources are present in separate gate environment".into(),
            true,
            Some(format!("ata gate {unit} --env separate")),
        );
    }

    // 7. Separate gate missing reproduce event.
    if raw.starts_with("separate gate requires a trusted reproduce event") {
        return (raw.to_owned(), true, Some(format!("ata reproduce {unit}")));
    }

    // 8. Visible comparison mismatch & completeness.
    if raw == "mismatches outside the approved contract" {
        return (
            "visible comparison has mismatches outside the approved contract".into(),
            false,
            None,
        );
    }
    if matches!(
        raw,
        "target observations are incomplete: missing, unexpected or unusable records"
            | "the report evaluates no behavioral assertion"
            | "original recording does not reproduce the baseline"
    ) {
        return (raw.to_owned(), false, None);
    }

    // 9. Hidden arm failure (zero hidden details!).
    if matches!(
        raw,
        "hidden arm failed comparison"
            | "hidden observations are incomplete"
            | "hidden arm was not run"
    ) {
        return ("hidden verification failed".into(), false, None);
    }

    // 10. Sealed arm failure (zero sealed details!).
    if raw.starts_with("sealed arm failed") || raw == "sealed observations are incomplete" {
        return ("sealed verification failed".into(), false, None);
    }

    // 11. Target build / run failure (zero raw stderr/stdout/paths!).
    if raw.starts_with("target.prepare:")
        || raw.starts_with("side_failure: target.prepare:")
        || raw.starts_with("target.run")
        || raw.starts_with("side_failure: target.run:")
        || raw.starts_with("side_failure: target.revision:")
        || raw.starts_with("invalid target replay record:")
    {
        return ("target build or execution failed".into(), false, None);
    }

    // 12. Configured check failure (preserve safe check id only, zero hidden/path/digest details!).
    if let Some(rest) = raw.strip_prefix("check \"")
        && let Some((check_id, _)) = rest.split_once('"')
        && is_name(check_id)
    {
        return (format!("configured check {check_id} failed"), false, None);
    }
    if raw.starts_with("target declared invalid checker identity")
        || raw == "target declared duplicate checker names"
        || raw.starts_with("side_failure: target.checkers:")
    {
        return ("a configured check failed".into(), false, None);
    }

    // 13. Safe status freshness & unsupported reasons.
    if matches!(
        raw,
        "baseline changed since gate"
            | "original revision changed since gate"
            | "contract changed since gate"
            | "policy changed since gate"
            | "tool snapshot changed since gate"
            | "target revision changed since gate"
            | "verification context changed since gate"
            | "no authenticated gate"
            | "no trusted baseline"
            | "no trusted baseline for this unit"
    ) || raw.starts_with("stale baseline: ")
        || raw.starts_with("not supported in this session: ")
        || raw.starts_with("not supported by this target: ")
    {
        return (raw.to_owned(), false, None);
    }

    // 14. Unrecognized reason fallback.
    (
        "verification check failed; see user-facing ATA diagnostics".into(),
        false,
        None,
    )
}
