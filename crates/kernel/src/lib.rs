//! State machine and invariants: the only writer of migration state and the only place a unit
//! becomes `verified` (via the gate event). Evidence is keyed by `(scenario_id, point)`; the
//! kernel never interprets scenario steps and knows no language, domain or execution shape.
//!
//! - `api`: `KernelApi` and `UserDecisionApi` request surface.
//! - `record`: recordings, added inputs, staged replacements and approved removals.
//! - `gate`: verification gate flow, attempts, hidden partitions, sealed inputs, replay records.
//! - `reproduce`: reproduce/replay flow and verification context digests.
//! - `plan`, `review`: comparison plans/contract checks; proposal reviews.
//! - `ledger`, `context`: session-log fold; per-call store view.
//! - `decisions`: decision modes, what proposals change, and who accepted it.
//! - `agent`, `independence`: agent-channel projection; independence verdicts and gate summaries.
//! - `latest`: units and their latest gates as they stand, without running anything.
//! - `hidden_view`: the hidden results of the latest gate, for the user only.
//! - `compare`: the built-in point-keyed comparator (`BuiltinComparator`).

mod agent;
mod api;
pub mod compare;
mod context;
mod decisions;
mod gate;
mod hidden_view;
pub mod independence;
mod latest;
mod ledger;
mod plan;
mod record;
mod reproduce;
mod review;

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::compare::{Comparator, CompareReport, ComparisonInForce, ComparisonSource, Status};
use ata_types::contract::{CompareSettings, Contract};
use ata_types::decisions::DecisionMode;
use ata_types::json::{parse_strict, serde_json::Value as Json};
use ata_types::policy::GatePolicy;
use ata_types::scenario::PointObservation;
use ata_types::sides::{
    ComponentIdentity, DiscoveredUnit, OriginalSide, SealedInputs, SideError, TargetSide,
};
use ata_types::state::{
    Action, Event, GateEvent, Proposal, ReproduceEvent, RerunRefusedEvent, Session, Store,
};

pub use agent::{agent_gate_response, sanitize_agent_error, sanitize_recording_error};
use context::Context;
use gate::Attempt;
pub use hidden_view::{HiddenFound, HiddenPart, HiddenView};
pub use latest::{LatestGate, UnitAtRest};
use ledger::Ledger;

/// Schema id of the gate report and evidence items.
pub const EVIDENCE_SCHEMA: &str = "urn:ata-protocol:schema:evidence:1";

/// Outcome of checking whether the latest trusted gate can be reused without re-running.
#[derive(Debug, Clone)]
pub enum GateCacheOutcome {
    /// Latest trusted gate is still current and reused (normal cache hit or refused `--again`).
    Hit(Box<GateResponse>),
    /// Something changed or no reusable gate exists; run a normal gate (`forced = false`).
    Run,
    /// Nothing changed and `--again` is permitted; run a forced gate (`forced = true`).
    RunForced,
}

/// Supplies RFC 3339 UTC timestamps for logged events.
pub trait Clock {
    /// The current UTC time.
    fn now(&self) -> String;
}

impl<F: Fn() -> String> Clock for F {
    fn now(&self) -> String {
        self()
    }
}

/// Synchronous kernel over installed sides, comparison, storage, and a clock.
pub struct Kernel {
    original: Box<dyn OriginalSide>,
    target: Box<dyn TargetSide>,
    comparator: Box<dyn Comparator>,
    store: Box<dyn Store>,
    clock: Box<dyn Clock>,
    agent_channel: bool,
    sealed_inputs: Option<Box<dyn SealedInputs>>,
}

impl Kernel {
    /// Let the final check and `reproduce` make sealed inputs with `maker`. Without one, a gate
    /// runs only what is stored.
    #[must_use]
    pub fn with_sealed_inputs(mut self, maker: Box<dyn SealedInputs>) -> Self {
        self.sealed_inputs = Some(maker);
        self
    }

    /// Construct with sides already bound to the project and selected target workspace.
    pub fn new(
        original: Box<dyn OriginalSide>,
        target: Box<dyn TargetSide>,
        comparator: Box<dyn Comparator>,
        store: Box<dyn Store>,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self {
            original,
            target,
            comparator,
            store,
            clock,
            agent_channel: false,
            sealed_inputs: None,
        }
    }

    /// Construct an agent-channel kernel already bound to agent projections.
    pub fn new_agent(
        original: Box<dyn OriginalSide>,
        target: Box<dyn TargetSide>,
        comparator: Box<dyn Comparator>,
        store: Box<dyn Store>,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self {
            original,
            target,
            comparator,
            store,
            clock,
            agent_channel: true,
            sealed_inputs: None,
        }
    }
    /// Declared checker component identities available on the bound target.
    pub fn checkers(&self) -> Result<Vec<ComponentIdentity>, ApiError> {
        self.target
            .checkers()
            .map_err(|err| side_failure("target.checkers", err))
    }

    /// Latest trusted reproduce event for `unit`, if any.
    pub fn latest_reproduce(&mut self, unit: &str) -> Result<Option<ReproduceEvent>, ApiError> {
        let ctx = self.open()?;
        Ok(ctx.ledger.reproduce.get(unit).cloned())
    }

    /// Active gate policy for `unit` (or the implicit policy when none is approved).
    pub fn active_policy(&mut self, unit: &str) -> Result<GatePolicy, ApiError> {
        let ctx = self.open()?;
        ctx.active_policy(unit)
    }

    /// Active approved contract for `unit` (or the implicit contract under tool defaults).
    pub fn active_contract(&mut self, unit: &str) -> Result<Contract, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(unit)?;
        let (contract, _, _) = self.contract_in_force(&ctx, &discovered)?;
        Ok(contract)
    }

    /// Current undecided `set-contract` proposals for `unit`, with their validated contracts.
    pub fn pending_contract_proposals(
        &mut self,
        unit: &str,
    ) -> Result<Vec<(Proposal, Contract)>, ApiError> {
        let ctx = self.open()?;
        let mut proposals = Vec::new();
        for proposal in ctx.ledger.undecided() {
            if proposal.unit == unit
                && proposal.action == Action::SetContract
                && let Some(contract) =
                    context::readable(ctx.contract_object(ledger::staged_object(proposal)))?
            {
                proposals.push((proposal.clone(), contract));
            }
        }
        Ok(proposals)
    }

    /// Contracts from trusted `set-contract` proposals for `unit` that the user rejected.
    pub fn rejected_contract_proposals(&mut self, unit: &str) -> Result<Vec<Contract>, ApiError> {
        let ctx = self.open()?;
        let mut contracts = Vec::new();
        for proposal in ctx.ledger.rejected_contracts(unit) {
            if let Some(contract) =
                context::readable(ctx.contract_object(ledger::staged_object(proposal)))?
            {
                contracts.push(contract);
            }
        }
        Ok(contracts)
    }

    /// Proposal id of `unit` that the user rejected last, if any.
    pub fn last_rejected_proposal(&mut self, unit: &str) -> Result<Option<String>, ApiError> {
        let ctx = self.open()?;
        Ok(ctx.ledger.last_rejected(unit).map(str::to_owned))
    }

    /// Declared source name for `unit` from the latest discovery, if known.
    pub fn unit_source(&mut self, unit: &str) -> Result<Option<String>, ApiError> {
        let ctx = self.open()?;
        Ok(ctx
            .units(false)
            .into_iter()
            .find(|u| u.id == unit)
            .map(|u| u.source))
    }

    /// Whether any units have been discovered in the session log (read-only, never invokes tools).
    pub fn has_discovered_units(&mut self) -> Result<bool, ApiError> {
        let ctx = self.open()?;
        Ok(!ctx.units(true).is_empty())
    }

    /// How often the pinned tool snapshot was replaced. Pinning the same copy again after a
    /// recovery does not count.
    pub fn snapshot_replacements(&mut self) -> Result<u64, ApiError> {
        Ok(self.open()?.ledger.snapshot_replacements())
    }

    /// Validate session trust, unit discovery and source support before staging a gate
    /// workspace or running copy-scan preparation.
    pub fn preflight_gate(&mut self, unit: &str) -> Result<(), ApiError> {
        let ctx = self.open()?;
        ctx.require_trusted()?;
        let Some(discovered) = ctx.units(true).into_iter().find(|u| u.id == unit) else {
            return Err(unknown(unit));
        };
        self.require_supported(&ctx.session, &discovered)
    }

    /// Check whether the latest trusted gate for `unit` can be reused without re-running.
    /// When `again` is true on the agent channel under `ask` mode and nothing bound has changed,
    /// commits a signed `rerun-refused` event and returns `Hit` with `rerun_refused: true`.
    pub fn check_gate_cache(
        &mut self,
        unit: &str,
        env: GateEnvironment,
        mode: VerificationMode,
        again: bool,
        original_present_paths: &[String],
    ) -> Result<GateCacheOutcome, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let Some(discovered) = ctx.units(true).into_iter().find(|u| u.id == unit) else {
            return Err(unknown(unit));
        };
        self.require_supported(&ctx.session, &discovered)?;
        self.finish_interrupted(&mut ctx, unit)?;
        self.check_gate_cache_in(
            &mut ctx,
            &discovered,
            env,
            mode,
            again,
            original_present_paths,
        )
    }

    fn check_gate_cache_in(
        &mut self,
        ctx: &mut Context,
        discovered: &DiscoveredUnit,
        env: GateEnvironment,
        mode: VerificationMode,
        again: bool,
        original_present_paths: &[String],
    ) -> Result<GateCacheOutcome, ApiError> {
        let unit = discovered.id.as_str();
        let Some((seq, gate)) = ctx.ledger.gate(unit) else {
            return Ok(GateCacheOutcome::Run);
        };
        let gate = gate.clone();
        let Some(report_digest) = gate.report_digest.as_deref() else {
            return Ok(GateCacheOutcome::Run);
        };
        if gate.target_revision.is_none() {
            return Ok(GateCacheOutcome::Run);
        }
        if env == GateEnvironment::Separate && !original_present_paths.is_empty() {
            return Ok(GateCacheOutcome::Run);
        }
        let Ok(report_text) = ctx.object(report_digest) else {
            return Ok(GateCacheOutcome::Run);
        };
        let Ok(report_json) = parse_strict(&report_text) else {
            return Ok(GateCacheOutcome::Run);
        };
        if report_json.get("mode").and_then(Json::as_str) != Some(mode.as_str()) {
            return Ok(GateCacheOutcome::Run);
        }
        let iso_method = match report_json
            .pointer("/independence/execution_isolation/method")
            .and_then(Json::as_str)
        {
            Some("separate") => IsolationMethod::Separate,
            Some("temp-dir") => IsolationMethod::TempDir,
            Some("none") => IsolationMethod::None,
            _ => return Ok(GateCacheOutcome::Run),
        };
        let env_matches = match env {
            GateEnvironment::Separate => iso_method == IsolationMethod::Separate,
            GateEnvironment::Local => {
                matches!(iso_method, IsolationMethod::TempDir | IsolationMethod::None)
            }
        };
        if !env_matches {
            return Ok(GateCacheOutcome::Run);
        }
        if !ctx.ledger.reproduce_seq(unit).is_none_or(|r| r < seq) {
            return Ok(GateCacheOutcome::Run);
        }
        if !self
            .gate_staleness_reasons(ctx, discovered, seq, &gate, iso_method)
            .is_empty()
        {
            return Ok(GateCacheOutcome::Run);
        }

        if !again {
            let resp = self.cached_gate_response(
                ctx,
                discovered,
                &gate,
                &report_json,
                mode,
                false,
                ctx.ledger.rerun_refused(unit).to_vec(),
            )?;
            return Ok(GateCacheOutcome::Hit(Box::new(resp)));
        }

        if self.agent_channel && ctx.history.mode == DecisionMode::Ask {
            let at = self.clock.now();
            ctx.tx.commit(
                Event::RerunRefused(RerunRefusedEvent {
                    unit: unit.to_owned(),
                    at: at.clone(),
                    mode: DecisionMode::Ask,
                }),
                Vec::new(),
            )?;
            let mut refused_at = ctx.ledger.rerun_refused(unit).to_vec();
            refused_at.push(at);
            let resp = self.cached_gate_response(
                ctx,
                discovered,
                &gate,
                &report_json,
                mode,
                true,
                refused_at,
            )?;
            return Ok(GateCacheOutcome::Hit(Box::new(resp)));
        }

        Ok(GateCacheOutcome::RunForced)
    }

    /// Run the verification gate with explicit environment, isolation, and copy-scan options.
    pub fn gate_with_options(
        &mut self,
        unit: String,
        options: GateOptions,
    ) -> Result<GateResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let Some(discovered) = ctx.units(true).into_iter().find(|u| u.id == unit) else {
            return Err(unknown(&unit));
        };
        self.require_supported(&ctx.session, &discovered)?;
        self.finish_interrupted(&mut ctx, &unit)?;
        let forced = match self.check_gate_cache_in(
            &mut ctx,
            &discovered,
            options.env,
            options.mode,
            options.again,
            &options.original_present_paths,
        )? {
            GateCacheOutcome::Hit(resp) => return Ok(*resp),
            GateCacheOutcome::Run => false,
            GateCacheOutcome::RunForced => true,
        };
        let decisions = self.decisions(&ctx, &discovered)?;
        let acceptance = self.contract_acceptance(&ctx, &discovered)?;
        let default_comparison = match self.target.default_compare(&discovered.source) {
            Some(settings) => ComparisonInForce {
                settings,
                source: ComparisonSource::Tool,
            },
            None => ComparisonInForce::default(),
        };
        let tool_provenance = ctx.ledger.tool_provenance(&ctx.session);
        let mut attempt = Attempt::new(
            GateEvent {
                unit: unit.clone(),
                at: String::new(),
                passed: false,
                inputs_digest: self.context_digest(&ctx.session, &unit, &discovered.source),
                baseline_digest: None,
                contract_digest: None,
                policy_digest: None,
                original_revision: None,
                target_revision: None,
                plan_digest: None,
                observations_digest: None,
                report_digest: None,
                revealed_digest: None,
                forced,
                counts: BTreeMap::new(),
                reasons: Vec::new(),
            },
            discovered.source.clone(),
            tool_provenance.clone(),
            ctx.ledger.contract_state(&unit),
            default_comparison,
            options.mode,
            options.isolation,
            options.copy_scan.clone(),
        );
        self.gate_checks(&discovered, &mut ctx, &mut attempt, &options);
        let gate::FinishedAttempt {
            event,
            objects,
            report,
            sealed_report,
            private_bundle,
            spent_store,
            comparison_in_force,
            errors_checked_by_kind_only,
            independence,
            sealed,
            isolation,
            copy_scan,
            checkers,
            arms,
            defaults,
            decisions,
            hidden_differences,
        } = attempt.finish(self.clock.now(), decisions, &acceptance);
        if let Some(bundle) = private_bundle {
            let report_digest = event
                .report_digest
                .as_deref()
                .expect("gate report digest is always assigned");
            let private_key = format!("gate-{}", &report_digest[7..]);
            ctx.tx.put_private(private_key, bundle)?;
        }
        ctx.tx.commit(Event::Gate(event.clone()), objects)?;
        if let Some((key, emptied)) = spent_store {
            // The verdict stands even if this fails: readers leave out what the event revealed.
            let _ = ctx.tx.put_private(key, emptied);
        }
        let runs = ctx.ledger.gate_runs(&unit) + 1;
        let forced_runs = ctx.ledger.forced_gate_runs(&unit) + u64::from(event.forced);
        let rerun_refused_at = ctx.ledger.rerun_refused(&unit).to_vec();
        let input_origins =
            independence::compute_input_origins(&ctx, &unit, &event, sealed.batch_size);
        let (outputs_matched, outputs_total, outputs_not_run) =
            independence::outputs_agreement(&event.counts);
        Ok(GateResponse {
            event,
            cached: false,
            rerun_refused: false,
            runs,
            forced_runs,
            rerun_refused_at,
            source: discovered.source,
            tool: tool_provenance,
            comparison: report,
            sealed_comparison: sealed_report,
            comparison_in_force,
            errors_checked_by_kind_only,
            outputs_matched,
            outputs_total,
            outputs_not_run,
            independence,
            sealed,
            execution_isolation: isolation,
            copy_scan,
            checkers,
            arms,
            input_origins,
            mode: options.mode,
            defaults,
            decisions,
            hidden_differences,
        })
    }

    fn unsupported_reason(&self, session: &Session, unit: &DiscoveredUnit) -> Option<String> {
        if let Some(pin) = &session.source
            && unit.source != *pin
        {
            return Some(format!(
                "not supported in this session: session is pinned to source `{pin}`, unit uses `{}`",
                unit.source
            ));
        }
        if !self.target.accepts_source(&unit.source) {
            return Some(format!(
                "not supported by this target: target `{}` does not accept source `{}`",
                session.target, unit.source
            ));
        }
        None
    }

    fn require_supported(&self, session: &Session, unit: &DiscoveredUnit) -> Result<(), ApiError> {
        if let Some(reason) = self.unsupported_reason(session, unit) {
            return Err(error(ErrorCode::UnsupportedSource, reason));
        }
        Ok(())
    }

    fn open(&self) -> Result<Context, ApiError> {
        let mut tx = self.store.lock()?;
        let session = tx.session()?.ok_or_else(|| {
            error(
                ErrorCode::NoSession,
                "nothing is set up here yet; run `ata start` first",
            )
        })?;
        let history = tx.history()?;
        let ledger = Ledger::read(&history)?;
        Ok(Context {
            tx,
            session,
            history,
            ledger,
        })
    }

    fn unit_status(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        mut reasons: Option<&mut Vec<String>>,
    ) -> UnitStatus {
        let unit = discovered.id.as_str();
        if let Some(msg) = self.unsupported_reason(&ctx.session, discovered) {
            if let Some(reasons) = &mut reasons {
                reasons.push(msg);
            }
            return UnitStatus::NotSupported;
        }
        let agent_only = reasons.is_none();
        let mut clean = true;
        let mut reason = |message: std::fmt::Arguments<'_>| {
            clean = false;
            if let Some(reasons) = &mut reasons {
                reasons.push(message.to_string());
            }
        };
        if ctx.history.trusted_from.is_none()
            && let Some(recovery) = ctx.history.recovery
        {
            reason(format_args!("{}", recovery.description()));
        }
        let Some(active) = ctx.ledger.active(unit) else {
            if ctx.awaits_recovery(unit) {
                reason(format_args!("historical baseline is unauthenticated"));
                return UnitStatus::Discovered;
            }
            let gate = ctx.ledger.gate(unit);
            if ctx.history.recovery.is_none()
                && let Some((seq, gate)) = gate
                && gate.baseline_digest.is_none()
            {
                if !gate.passed {
                    if let Some(reasons) = reasons {
                        reasons.extend(gate.reasons.iter().cloned());
                    }
                    return UnitStatus::Discovered;
                }
                let contract = ctx.ledger.contract(unit);
                if contract.is_none()
                    || contract.is_some_and(|(_, approved)| *approved >= seq)
                    || contract.map(|(digest, _)| digest) != gate.contract_digest.as_ref()
                {
                    reason(format_args!("contract changed since gate"));
                }
                let policy = ctx.ledger.policy(unit);
                if policy.is_some_and(|(_, approved)| *approved >= seq)
                    || policy.map(|(digest, _)| digest) != gate.policy_digest.as_ref()
                {
                    reason(format_args!("policy changed since gate"));
                }
                if ctx
                    .ledger
                    .current_snapshot_seq()
                    .is_some_and(|snap_seq| snap_seq >= seq)
                {
                    reason(format_args!("tool snapshot changed since gate"));
                }
                if let Err(detail) = ctx.gate_evidence(gate) {
                    reason(format_args!("{detail}"));
                }
                if gate.inputs_digest != self.context_digest(&ctx.session, unit, &discovered.source)
                {
                    reason(format_args!("verification context changed since gate"));
                }
                match self.target.revision(unit.to_owned()) {
                    Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => {}
                    Ok(_) => reason(format_args!("target revision changed since gate")),
                    Err(err) => reason(format_args!(
                        "{}: target.revision: {}",
                        ErrorCode::SideFailure.as_str(),
                        err.message
                    )),
                }
                if clean {
                    return UnitStatus::Verified;
                }
                return UnitStatus::Discovered;
            }
            reason(format_args!("no trusted baseline"));
            return UnitStatus::Discovered;
        };
        let trusted = match ctx.baseline(unit) {
            Ok(trusted) => trusted,
            Err(err) => {
                reason(format_args!("{err}"));
                return UnitStatus::Discovered;
            }
        };
        let baseline = &trusted.set;
        if let Some(baseline_source) = &baseline.source
            && baseline_source != &discovered.source
        {
            reason(format_args!(
                "stale baseline: unit source changed from {:?} to {:?}",
                baseline_source, discovered.source
            ));
            return UnitStatus::Discovered;
        }
        let gate = ctx.ledger.gate(unit);
        if agent_only && !gate.is_some_and(|(_, gate)| gate.passed) {
            return UnitStatus::Recorded;
        }
        match self
            .original
            .revision(unit.to_owned(), discovered.source.clone())
        {
            Ok(revision) if revision == baseline.revision => {
                match self.unrecorded_inputs(ctx, &trusted) {
                    Ok(None) => {}
                    Ok(Some(unrecorded)) => reason(format_args!("{unrecorded}")),
                    Err(err) => reason(format_args!("{err}")),
                }
            }
            Ok(_) => reason(format_args!("stale original revision")),
            Err(err) => reason(format_args!(
                "{}: original.revision: {}",
                ErrorCode::SideFailure.as_str(),
                err.message
            )),
        }
        match gate {
            None => reason(format_args!("no authenticated gate")),
            Some((_, gate)) if !gate.passed => {
                if let Some(reasons) = reasons {
                    reasons.extend(gate.reasons.iter().cloned());
                }
            }
            Some((seq, gate)) => {
                if active.seq >= seq || gate.baseline_digest.as_ref() != Some(&active.digest) {
                    reason(format_args!("baseline changed since gate"));
                }
                let contract = ctx.ledger.contract(unit);
                if contract.is_some_and(|(_, approved)| *approved >= seq)
                    || contract.map(|(digest, _)| digest) != gate.contract_digest.as_ref()
                {
                    reason(format_args!("contract changed since gate"));
                }
                let policy = ctx.ledger.policy(unit);
                if policy.is_some_and(|(_, approved)| *approved >= seq)
                    || policy.map(|(digest, _)| digest) != gate.policy_digest.as_ref()
                {
                    reason(format_args!("policy changed since gate"));
                }
                if ctx
                    .ledger
                    .current_snapshot_seq()
                    .is_some_and(|snap_seq| snap_seq >= seq)
                {
                    reason(format_args!("tool snapshot changed since gate"));
                }
                if gate.original_revision.as_deref() != Some(&baseline.revision) {
                    reason(format_args!("original revision changed since gate"));
                }
                if let Err(detail) = ctx.gate_evidence(gate) {
                    reason(format_args!("{detail}"));
                }
                if gate.inputs_digest != self.context_digest(&ctx.session, unit, &discovered.source)
                {
                    reason(format_args!("verification context changed since gate"));
                }
                match self.target.revision(unit.to_owned()) {
                    Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => {}
                    Ok(_) => reason(format_args!("target revision changed since gate")),
                    Err(err) => reason(format_args!(
                        "{}: target.revision: {}",
                        ErrorCode::SideFailure.as_str(),
                        err.message
                    )),
                }
                if clean {
                    return UnitStatus::Verified;
                }
            }
        }
        UnitStatus::Recorded
    }
}

fn error(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
    }
}

fn unknown(unit: &str) -> ApiError {
    error(ErrorCode::UnknownUnit, format!("unknown unit {unit:?}"))
}

fn invalid(message: impl Into<String>) -> ApiError {
    error(ErrorCode::InvalidStateFile, message)
}

fn unauthenticated_history() -> ApiError {
    error(
        ErrorCode::UnauthenticatedHistory,
        "local history cannot be authenticated; the user must authorize recovery",
    )
}

fn side_failure(method: &str, err: SideError) -> ApiError {
    error(ErrorCode::SideFailure, format!("{method}: {}", err.message))
}

pub(crate) fn count_errors_checked_by_kind_only<'a>(
    report: &CompareReport,
    recorded: impl Iterator<Item = &'a PointObservation>,
    settings: CompareSettings,
) -> u64 {
    if settings.messages || settings.error_native {
        return 0;
    }
    let baseline_errors: BTreeSet<(&str, &str)> = recorded
        .filter(|obs| {
            matches!(
                obs.observation.result,
                Some(ata_types::scenario::Outcome::Error(_))
            )
        })
        .map(|obs| (obs.scenario_id.as_str(), obs.point.as_str()))
        .collect();
    report
        .points
        .iter()
        .filter(|point| {
            let compared = point.outcomes.iter().any(|o| {
                !matches!(
                    o.status,
                    Status::Excluded | Status::Missing | Status::NotRun
                )
            });
            if !compared {
                return false;
            }
            if point.baseline.is_some() || point.target.is_some() {
                matches!(
                    point.baseline.as_ref().and_then(|o| o.result.as_ref()),
                    Some(ata_types::scenario::Outcome::Error(_))
                ) && matches!(
                    point.target.as_ref().and_then(|o| o.result.as_ref()),
                    Some(ata_types::scenario::Outcome::Error(_))
                )
            } else {
                point.verdict() == Status::Match
                    && baseline_errors.contains(&(point.scenario_id.as_str(), point.point.as_str()))
            }
        })
        .count() as u64
}
