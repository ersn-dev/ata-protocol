//! State machine and invariants.
//!
//! The only writer of migration state; the only place a unit becomes `verified` (via the
//! gate event). Evidence is keyed by `(scenario_id, point)`; the kernel never interprets the
//! steps inside a scenario and knows no language, domain or execution shape.

mod agent;
pub mod confidence;
mod context;
mod gate;
mod ledger;
mod plan;
mod replay_records;
mod review;

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{
    Comparator, CompareReport, CompareRequest, ComparisonInForce, ComparisonSource, Status,
};
use ata_types::confidence::{ConfidenceRequest, ConfidenceResponse};
use ata_types::contract::{CompareSettings, Contract};
use ata_types::json::{digest, is_digest};
use ata_types::policy::GatePolicy;
use ata_types::scenario::{ExecutionReply, Scenario, is_name};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::{
    ComponentIdentity, DiscoveredUnit, OriginalSide, Recording, SideError, TargetSide,
};
use ata_types::state::{
    Action, Decision, DiscoverEvent, Event, GateEvent, Proposal, RecordEntry, RecordEvent,
    ReproduceEvent, Session, SessionConfig, SnapshotEvent, StagedObject, Store,
    verification_context,
};

pub use agent::{agent_gate_response, sanitize_agent_error};
use context::{Context, sealed_pool_key};
use gate::{Attempt, eligible_ids, persisted_partition};

enum AgentHidden {
    None,
    Partitioned(BTreeSet<String>),
    Unpartitioned,
}

struct ReplayOutcome {
    status: Result<(), String>,
    full_records: Option<String>,
    public_records: Option<String>,
    visible_report: CompareReport,
    hidden_report: Option<CompareReport>,
}
use ledger::Ledger;
use plan::{combined_plan, combined_scenarios, stamp_baseline_kinds, validate_contract_for_unit};
use replay_records::{record_text, record_texts};

/// Schema id of the gate report and evidence items.
pub const EVIDENCE_SCHEMA: &str = "urn:ata-protocol:schema:evidence:1";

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
}

impl Kernel {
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
        }
    }

    /// Construct an agent-channel kernel already bound to review guards and projections.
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

    /// Validate session trust, unit discovery, source support, and agent review guards before
    /// staging a gate workspace or running copy-scan preparation.
    pub fn preflight_gate(&mut self, unit: &str, agent_channel: bool) -> Result<(), ApiError> {
        let ctx = self.open()?;
        ctx.require_trusted()?;
        let Some(discovered) = ctx.units(true).into_iter().find(|u| u.id == unit) else {
            return Err(unknown(unit));
        };
        self.require_supported(&ctx.session, &discovered)?;
        if agent_channel && ctx.ledger.pending_units().any(|pending| pending == unit) {
            return Err(error(
                ErrorCode::ReviewRequired,
                "a current proposal awaits a user decision",
            ));
        }
        Ok(())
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
        self.require_agent_work(&ctx, |pending| pending == unit)?;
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
            private_bundle,
            comparison_in_force,
            errors_checked_by_kind_only,
            independence,
            defaults,
        } = attempt.finish(self.clock.now());
        if let Some(bundle) = private_bundle {
            let report_digest = event
                .report_digest
                .as_deref()
                .expect("gate report digest is always assigned");
            let private_key = format!("gate-{}", &report_digest[7..]);
            ctx.tx.put_private(private_key, bundle)?;
        }
        ctx.tx.commit(Event::Gate(event.clone()), objects)?;
        let (outputs_matched, outputs_total, outputs_not_run) =
            confidence::outputs_agreement(&event.counts);
        Ok(GateResponse {
            event,
            source: discovered.source,
            tool: tool_provenance,
            comparison: report,
            comparison_in_force,
            errors_checked_by_kind_only,
            outputs_matched,
            outputs_total,
            outputs_not_run,
            independence,
            mode: options.mode,
            defaults,
        })
    }

    /// Reproduce a unit's baseline on the original side and append a signed `reproduce` event.
    pub fn reproduce(
        &mut self,
        unit: String,
        fingerprints_digest: Option<String>,
        fingerprints_object: Option<StagedObject>,
    ) -> Result<ReproduceResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let Some(discovered) = ctx.units(true).into_iter().find(|u| u.id == unit) else {
            return Err(unknown(&unit));
        };
        self.require_supported(&ctx.session, &discovered)?;
        if let Some(fp_digest) = &fingerprints_digest
            && !is_digest(fp_digest)
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "invalid fingerprints digest",
            ));
        }
        if let Some(fp_obj) = &fingerprints_object
            && fingerprints_digest.as_deref() != Some(fp_obj.digest.as_str())
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "fingerprints object digest does not match fingerprints_digest",
            ));
        }
        let (b0, b0_digest, revealed, _) = ctx.effective_baseline(&unit)?;
        if let Some(baseline_source) = &b0.source
            && baseline_source != &discovered.source
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "stale baseline: unit source changed from {:?} to {:?}",
                    baseline_source, discovered.source
                ),
            ));
        }
        let (contract, _, _) = ctx.active_contract(
            &unit,
            self.target.default_compare(&discovered.source),
            self.target.default_may_differ(&discovered.source),
        )?;
        let original_revision = self
            .original
            .revision(unit.clone(), discovered.source.clone())
            .map_err(|err| side_failure("original.revision", err))?;
        if original_revision != b0.revision {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "stale original revision: current {original_revision:?} does not match active baseline {:?}",
                    b0.revision
                ),
            ));
        }
        let mut original_observations_text: Option<String> = None;
        let mut sets = self.record_original(
            vec![discovered.clone()],
            Some(&mut original_observations_text),
        )?;
        let original = sets.pop().expect("one recording for one unit");
        if original.unit != b0.unit
            || original.revision != b0.revision
            || !original
                .scenarios
                .iter()
                .map(|scenario| &scenario.scenario_id)
                .eq(b0.scenarios.iter().map(|scenario| &scenario.scenario_id))
        {
            return Err(error(
                ErrorCode::SideFailure,
                "original recording does not reproduce the baseline",
            ));
        }
        let reproduced = self.comparator.reproduce(CompareRequest {
            plan: plan::baseline_plan(&b0),
            contract: contract.clone(),
            reply: Some(ExecutionReply {
                observations: original.observations,
                failures: Vec::new(),
            }),
        });
        if !reproduced.complete() || !reproduced.no_mismatch() {
            return Err(error(
                ErrorCode::SideFailure,
                "original recording does not reproduce the baseline",
            ));
        }
        let revealed_reproduced: Vec<SealedEntry> = revealed
            .iter()
            .filter(|entry| entry.baseline_kind == BaselineKind::Reproduced)
            .cloned()
            .collect();
        if !revealed_reproduced.is_empty() {
            let rev_scenarios: Vec<Scenario> = revealed_reproduced
                .iter()
                .map(|entry| entry.scenario.clone())
                .collect();
            let (rev, mut reply) = self
                .original
                .run_scenarios(unit.clone(), discovered.source.clone(), rev_scenarios)
                .map_err(|err| side_failure("original.run_scenarios", err))?;
            if rev != b0.revision {
                return Err(error(
                    ErrorCode::SideFailure,
                    "original revision changed during baseline reproduction",
                ));
            }
            reply
                .observations
                .iter_mut()
                .try_for_each(|record| record.take_received_canonical().map(drop))
                .map_err(|err| {
                    error(
                        ErrorCode::SideFailure,
                        format!("invalid original replay record: {err}"),
                    )
                })?;
            let reproduced_rev = self.comparator.reproduce(CompareRequest {
                plan: plan::sealed_entries_plan(&revealed_reproduced),
                contract,
                reply: Some(reply),
            });
            if !reproduced_rev.complete() || !reproduced_rev.no_mismatch() {
                return Err(error(
                    ErrorCode::SideFailure,
                    "original recording does not reproduce revealed baseline scenarios",
                ));
            }
        }
        let obs_text = original_observations_text.unwrap_or_else(|| "[]".into());
        let original_observations_digest = digest(&obs_text);
        let mut objects = vec![StagedObject::text(
            original_observations_digest.clone(),
            obs_text,
        )];
        if let Some(fp_obj) = fingerprints_object {
            objects.push(fp_obj);
        }
        let event = ReproduceEvent {
            at: self.clock.now(),
            unit: unit.clone(),
            baseline_digest: b0_digest.clone(),
            original_revision: original_revision.clone(),
            fingerprints_digest: fingerprints_digest.clone(),
            original_observations_digest: original_observations_digest.clone(),
        };
        let log_event = ctx.tx.commit(Event::Reproduce(event), objects)?;
        Ok(ReproduceResponse {
            event: log_event,
            unit,
            baseline_digest: b0_digest,
            original_revision,
            fingerprints_digest,
            original_observations_digest,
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

    fn compare_in<T>(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        filter_for_agent: bool,
        metadata: impl FnOnce(Option<&str>, &Contract, &str) -> T,
    ) -> Result<(T, CompareReport, ComparisonInForce, u64), ApiError> {
        let unit = discovered.id.as_str();
        let (contract, source, _) = ctx.active_contract(
            unit,
            self.target.default_compare(&discovered.source),
            self.target.default_may_differ(&discovered.source),
        )?;
        let comparison_in_force = ComparisonInForce {
            settings: contract.compare,
            source,
        };
        let (b0, b0_digest, revealed, effective) = match ctx.ledger.record(unit) {
            Some(_) => {
                let (b0, b0_digest, revealed, effective) = ctx.effective_baseline(unit)?;
                (Some(b0), Some(b0_digest), revealed, Some(effective))
            }
            None if ctx.ledger.untrusted_record(unit) => return Err(unauthenticated_history()),
            None if ctx.history.recovery.is_some() => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!(
                        "no trusted baseline for {unit:?}; baseline-free verification is not eligible after recovery"
                    ),
                ));
            }
            None if contract.digest().is_some() && !contract.scenarios.is_empty() => {
                (None, None, Vec::new(), None)
            }
            None => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!("no trusted baseline for {unit:?}"),
                ));
            }
        };
        validate_contract_for_unit(&contract, effective.as_ref())?;
        let scenarios = combined_scenarios(effective.as_ref(), &contract);
        let static_scenarios = combined_scenarios(b0.as_ref(), &contract);
        let hidden = if filter_for_agent {
            let tool_hidden = self
                .target
                .default_policy(&discovered.source)
                .and_then(|p| p.hidden_count)
                .unwrap_or(0);
            Self::resolve_agent_hidden(
                ctx,
                unit,
                b0_digest.as_deref(),
                &contract,
                &static_scenarios,
                tool_hidden,
            )?
        } else {
            AgentHidden::None
        };
        self.check_observations(&scenarios)?;
        let revision = self
            .target
            .prepare(unit.to_owned())
            .map_err(|err| side_failure("target.prepare", err))?;
        let metadata = metadata(b0_digest.as_deref(), &contract, &revision);
        let hidden_filter = match &hidden {
            AgentHidden::Partitioned(ids) => ids.clone(),
            _ => BTreeSet::new(),
        };
        let outcome = self.replay(
            unit,
            revision,
            &scenarios,
            effective.as_ref(),
            contract,
            false,
            &hidden_filter,
        );
        outcome
            .status
            .map_err(|err| error(ErrorCode::SideFailure, err))?;
        let mut report = match hidden {
            AgentHidden::None | AgentHidden::Partitioned(_) => outcome.visible_report,
            AgentHidden::Unpartitioned => CompareReport {
                arm_kind: "visible".into(),
                points: Vec::new(),
                unexpected: Vec::new(),
                failures: Vec::new(),
                unapplied: Vec::new(),
                warnings: Vec::new(),
            },
        };
        stamp_baseline_kinds(&mut report, &revealed);
        let errors_checked_by_kind_only = count_errors_checked_by_kind_only(
            &report,
            effective.as_ref(),
            comparison_in_force.settings,
        );
        Ok((
            metadata,
            report,
            comparison_in_force,
            errors_checked_by_kind_only,
        ))
    }

    /// The agent view hides the partition persisted for the current bound inputs; before the
    /// first gate draws it, the agent sees no point at all.
    fn resolve_agent_hidden(
        ctx: &Context,
        unit: &str,
        baseline_digest: Option<&str>,
        contract: &Contract,
        scenarios: &[Scenario],
        tool_hidden: u64,
    ) -> Result<AgentHidden, ApiError> {
        let policy = ctx.active_policy(unit)?;
        let hidden_count = if !policy.is_implicit() {
            policy.hidden_count
        } else {
            tool_hidden
        };
        if hidden_count == 0 {
            return Ok(AgentHidden::None);
        }
        Ok(
            match persisted_partition(
                ctx.tx.as_ref(),
                unit,
                policy.digest().as_deref(),
                contract.digest().as_deref(),
                baseline_digest,
                &eligible_ids(scenarios),
                hidden_count,
            )? {
                Some(ids) => AgentHidden::Partitioned(ids),
                None => AgentHidden::Unpartitioned,
            },
        )
    }

    fn open(&self) -> Result<Context, ApiError> {
        let mut tx = self.store.lock()?;
        let session = tx
            .session()?
            .ok_or_else(|| error(ErrorCode::NoSession, "initialize a session first"))?;
        let history = tx.history()?;
        let ledger = Ledger::read(&history)?;
        Ok(Context {
            tx,
            session,
            history,
            ledger,
        })
    }

    /// Run the original side and build candidate baseline sets, in request order.
    fn record_original(
        &mut self,
        units: Vec<DiscoveredUnit>,
        mut replay_records: Option<&mut Option<String>>,
    ) -> Result<Vec<BaselineSet>, ApiError> {
        let expected = units.clone();
        let recordings = self
            .original
            .record(units)
            .map_err(|err| side_failure("original.record", err))?;
        if recordings.len() != expected.len() {
            return Err(error(
                ErrorCode::SideFailure,
                "original.record did not return one recording per unit",
            ));
        }
        recordings
            .into_iter()
            .zip(expected)
            .map(|(recording, expected_unit)| {
                let Recording {
                    unit: recorded,
                    source: recorded_source,
                    revision,
                    mut scenarios,
                    mut reply,
                } = recording;
                if recorded != expected_unit.id {
                    return Err(error(
                        ErrorCode::SideFailure,
                        format!(
                            "original.record returned {recorded:?}, expected {:?}",
                            expected_unit.id
                        ),
                    ));
                }
                if recorded_source != expected_unit.source {
                    return Err(error(
                        ErrorCode::SideFailure,
                        format!(
                            "original.record returned source {recorded_source:?} for {:?}, expected {:?}",
                            expected_unit.id, expected_unit.source
                        ),
                    ));
                }
                if let Some(records) = replay_records.as_deref_mut() {
                    *records = Some(record_text(&mut reply).map_err(|err| {
                        error(
                            ErrorCode::SideFailure,
                            format!("invalid original replay record: {err}"),
                        )
                    })?);
                }
                // Stored baselines revalidate scenario ids while decoding. Side-supplied
                // scenarios can be mutated after decoding, so recheck before using them.
                for scenario in &mut scenarios {
                    let canonical = Scenario::from_body(std::mem::take(&mut scenario.body))
                        .map_err(|err| {
                            error(
                                ErrorCode::SideFailure,
                                format!("invalid original scenario: {err}"),
                            )
                        })?;
                    if canonical.scenario_id != scenario.scenario_id {
                        return Err(error(
                            ErrorCode::SideFailure,
                            format!(
                                "original scenario {} does not match its body digest",
                                scenario.scenario_id
                            ),
                        ));
                    }
                    *scenario = canonical;
                }
                self.check_observations(&scenarios)?;
                plan::build_baseline(
                    expected_unit.id,
                    expected_unit.source,
                    revision,
                    scenarios,
                    reply,
                )
                .map_err(|err| error(ErrorCode::SideFailure, err))
            })
            .collect()
    }

    fn check_observations(
        &self,
        scenarios: &[ata_types::scenario::Scenario],
    ) -> Result<(), ApiError> {
        let supported = self.target.identity().observations;
        for point in scenarios
            .iter()
            .flat_map(ata_types::scenario::Scenario::points)
        {
            if let Some(name) = point
                .components
                .iter()
                .find(|name| *name != "result" && !supported.contains(name))
            {
                return Err(error(
                    ErrorCode::UnsupportedObservation,
                    format!("target does not support observation {name:?}"),
                ));
            }
        }
        Ok(())
    }

    fn context_digest(&self, session: &Session, unit: &str, source: &str) -> String {
        verification_context(
            unit,
            session,
            self.original.identity_for(source),
            self.target.identity(),
        )
    }

    fn separate_context_digest(&self, session: &Session, unit: &str, source: &str) -> String {
        let target_id = self.target.identity();
        let separate_original = ata_types::sides::SideIdentity {
            tool: target_id.tool.clone(),
            version: target_id.version.clone(),
            name: source.to_owned(),
            observations: Vec::new(),
        };
        verification_context(unit, session, separate_original, target_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn replay(
        &mut self,
        unit: &str,
        revision: String,
        scenarios: &[Scenario],
        baseline: Option<&BaselineSet>,
        contract: Contract,
        capture: bool,
        hidden_ids: &BTreeSet<String>,
    ) -> ReplayOutcome {
        let run = self
            .target
            .run(unit.to_owned(), revision, scenarios.to_vec());
        let (status, full_records, public_records, reply) = match run {
            Ok(mut reply) => {
                let records = if capture {
                    record_texts(&mut reply, hidden_ids)
                        .map(|(full, public)| (Some(full), Some(public)))
                } else {
                    reply
                        .observations
                        .iter_mut()
                        .try_for_each(|record| record.take_received_canonical().map(drop))
                        .map(|()| (None, None))
                };
                match records {
                    Ok((full, public)) => (Ok(()), full, public, Some(reply)),
                    Err(err) => (
                        Err(format!("invalid target replay record: {err}")),
                        None,
                        None,
                        None,
                    ),
                }
            }
            Err(err) => (
                Err(format!("target.run: {}", err.message)),
                None,
                None,
                None,
            ),
        };
        let plan = combined_plan(baseline, &contract);
        if hidden_ids.is_empty() {
            let visible_report = self.comparator.compare(CompareRequest {
                plan,
                contract,
                reply,
            });
            ReplayOutcome {
                status,
                full_records,
                public_records,
                visible_report,
                hidden_report: None,
            }
        } else {
            let (visible_report, hidden_report) =
                self.compare_arms(plan, &contract, reply, hidden_ids);
            ReplayOutcome {
                status,
                full_records,
                public_records,
                visible_report,
                hidden_report: Some(hidden_report),
            }
        }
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
        let Some((record_seq, baseline_digest)) = ctx.ledger.record(unit) else {
            if ctx.ledger.untrusted_record(unit) {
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
        let baseline = match ctx.baseline_set(baseline_digest) {
            Ok(set) => set,
            Err(err) => {
                reason(format_args!("{err}"));
                return UnitStatus::Discovered;
            }
        };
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
            Ok(revision) if revision == baseline.revision => {}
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
                if record_seq >= seq || gate.baseline_digest.as_deref() != Some(baseline_digest) {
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

impl KernelApi for Kernel {
    fn init(&mut self, request: InitRequest) -> Result<InitResponse, ApiError> {
        let mut tx = self.store.lock()?;
        if request.snapshot && request.initial_snapshot.is_none() {
            return Err(error(
                ErrorCode::InvalidRequest,
                "snapshotted session initialization requires initial snapshot objects",
            ));
        }
        if !request.snapshot && request.initial_snapshot.is_some() {
            return Err(error(
                ErrorCode::InvalidRequest,
                "non-snapshotted session initialization must not include initial snapshot objects",
            ));
        }
        let session = tx.initialize(SessionConfig {
            tool: request.tool,
            manifest: request.manifest,
            source: request.source,
            target: request.target,
            workspace: request.workspace,
            snapshot: request.snapshot,
        })?;
        if let Some(commit) = request.initial_snapshot {
            let event = SnapshotEvent {
                at: self.clock.now(),
                snapshot_digest: commit.snapshot_digest,
                replaces: None,
            };
            tx.commit(Event::Snapshot(event), commit.objects)?;
        }
        Ok(InitResponse { session })
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        self.require_agent_work(&ctx, |_| true)?;
        let units = self
            .original
            .discover()
            .map_err(|err| side_failure("original.discover", err))?;
        let mut distinct = BTreeSet::new();
        if let Some(invalid_unit) = units
            .iter()
            .find(|unit| unit.id.is_empty() || !is_name(&unit.source) || !distinct.insert(&unit.id))
        {
            return Err(error(
                ErrorCode::SideFailure,
                format!(
                    "original.discover returned an invalid or repeated unit {:?}",
                    invalid_unit.id
                ),
            ));
        }
        let event = DiscoverEvent {
            at: self.clock.now(),
            units: units.clone(),
        };
        ctx.tx.commit(Event::Discover(event), Vec::new())?;
        Ok(DiscoverResponse { units })
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let known = ctx.units(true);
        let units: Vec<DiscoveredUnit> = match request.units {
            None => known
                .into_iter()
                .filter(|unit| self.unsupported_reason(&ctx.session, unit).is_none())
                .collect(),
            Some(requested) => {
                let mut distinct = BTreeSet::new();
                if let Some(duplicate) = requested.iter().find(|unit| !distinct.insert(*unit)) {
                    return Err(error(
                        ErrorCode::InvalidRequest,
                        format!("duplicate requested unit {duplicate:?}"),
                    ));
                }
                let mut selected = Vec::with_capacity(requested.len());
                for id in requested {
                    let Some(unit) = known.iter().find(|u| u.id == id) else {
                        return Err(unknown(&id));
                    };
                    self.require_supported(&ctx.session, unit)?;
                    selected.push(unit.clone());
                }
                selected
            }
        };
        self.require_agent_work(&ctx, |pending| units.iter().any(|unit| unit.id == pending))?;
        let recovered = ctx.history.recovery.is_some();
        // Approved candidates are published as reviewed; others are recorded afresh.
        let mut approved = BTreeMap::new();
        let mut run = Vec::new();
        for unit in &units {
            let current = ctx.ledger.record(&unit.id).map(|(seq, _)| seq);
            if (current.is_some() || recovered)
                && let Some(proposal) = ctx.ledger.rerecord(&unit.id, current)
            {
                approved.insert(unit.id.clone(), proposal.clone());
                continue;
            }
            run.push(unit.clone());
        }
        let candidates = if run.is_empty() {
            Vec::new()
        } else {
            self.record_original(run.clone(), None)?
        };
        let mut fresh: BTreeMap<String, BaselineSet> =
            run.into_iter().map(|u| u.id).zip(candidates).collect();
        let mut entries = Vec::new();
        let mut contents = Vec::new();
        let mut recorded = Vec::new();
        let mut pending = Vec::new();
        for discovered in units {
            let unit = discovered.id;
            let source = discovered.source;
            if let Some(proposal) = approved.remove(&unit) {
                let candidate = proposal
                    .candidate_digest
                    .clone()
                    .expect("re-record has a candidate");
                let text = ctx.object(&candidate)?;
                text.parse::<BaselineSet>()
                    .map_err(|err| invalid(format!("staged candidate: {err}")))?;
                contents.push(StagedObject::text(candidate.clone(), text));
                entries.push(RecordEntry {
                    unit: unit.clone(),
                    source: Some(source),
                    baseline_digest: candidate.clone(),
                    approval: Some(proposal.id.clone()),
                });
                recorded.push(RecordedUnit {
                    unit,
                    baseline_digest: candidate,
                });
                continue;
            }
            let set = fresh.remove(&unit).expect("recorded unit");
            let text = set.to_canonical();
            let baseline = digest(&text);
            let current = ctx.ledger.record(&unit).map(|(seq, _)| seq);
            if current.is_none() && !recovered {
                contents.push(StagedObject::text(baseline.clone(), text));
                entries.push(RecordEntry {
                    unit: unit.clone(),
                    source: Some(source),
                    baseline_digest: baseline.clone(),
                    approval: None,
                });
                recorded.push(RecordedUnit {
                    unit,
                    baseline_digest: baseline,
                });
                continue;
            }
            // Replacement, or first publication after recovery: stage for approval.
            let proposal = match ctx.ledger.pending_rerecord(&unit, current, &baseline) {
                Some(existing) => existing.id.clone(),
                None => {
                    let proposal = Proposal {
                        id: ctx.ledger.next_id(),
                        at: self.clock.now(),
                        unit: unit.clone(),
                        action: Action::ReRecord,
                        candidate_digest: Some(baseline.clone()),
                        replaces: Some(current),
                        contract_digest: None,
                        prior_contract_digest: None,
                        policy_digest: None,
                        prior_policy_digest: None,
                        reason: if current.is_some() {
                            "replace the trusted baseline".into()
                        } else {
                            "first baseline publication in this unit after recovery".into()
                        },
                    };
                    let id = proposal.id.clone();
                    ctx.tx.commit(
                        Event::Propose(proposal),
                        vec![StagedObject::text(baseline.clone(), text)],
                    )?;
                    ctx.history = ctx.tx.history()?;
                    ctx.ledger = Ledger::read(&ctx.history)?;
                    id
                }
            };
            pending.push(PendingUnit {
                unit,
                proposal,
                candidate_digest: baseline,
            });
        }
        if !entries.is_empty() {
            let event = RecordEvent {
                at: self.clock.now(),
                baselines: entries,
            };
            ctx.tx.commit(Event::Record(event), contents)?;
        }
        Ok(RecordResponse { recorded, pending })
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        ctx.trusted_baseline(&request.unit)
    }

    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        self.require_agent_work(&ctx, |unit| unit == request.unit)?;
        let files = self
            .target
            .files(request.unit)
            .map_err(|err| side_failure("target.files", err))?;
        Ok(FilesResponse { files })
    }

    fn compare(&mut self, request: UnitRequest) -> Result<CompareResponse, ApiError> {
        let ctx = self.open()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        self.require_agent_work(&ctx, |unit| unit == request.unit)?;
        let filter_for_agent = self.agent_channel;
        let (
            (target_revision, baseline, contract),
            report,
            comparison_in_force,
            errors_checked_by_kind_only,
        ) = self.compare_in(
            &ctx,
            &discovered,
            filter_for_agent,
            |baseline_digest, contract, revision| {
                (
                    revision.to_owned(),
                    baseline_digest.map(str::to_owned),
                    contract.digest(),
                )
            },
        )?;
        Ok(CompareResponse {
            target_revision,
            baseline_digest: baseline,
            contract_digest: contract,
            comparison: report,
            comparison_in_force,
            errors_checked_by_kind_only,
        })
    }

    fn propose_contract(
        &mut self,
        request: ProposeContractRequest,
    ) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        let candidate = Contract::parse(&request.contract).map_err(|err| {
            error(
                ErrorCode::InvalidRequest,
                format!("invalid contract: {err}"),
            )
        })?;
        if candidate.unit != request.unit {
            return Err(error(
                ErrorCode::InvalidRequest,
                "contract unit must equal the proposal unit",
            ));
        }
        let effective = match ctx.ledger.record(&request.unit) {
            Some(_) => Some(ctx.effective_baseline(&request.unit)?.3),
            None => None,
        };
        validate_contract_for_unit(&candidate, effective.as_ref())?;
        let prior = ctx
            .ledger
            .contract(&request.unit)
            .map(|(digest, _)| digest.clone());
        if let Some(prior) = &prior {
            let active = ctx.contract_object(prior)?;
            if candidate.revision != active.revision + 1 {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!("a revision must have revision {}", active.revision + 1),
                ));
            }
        }
        let contract_digest = candidate
            .digest()
            .expect("parsed candidate contract has a digest");
        let proposal = Proposal {
            id: ctx.ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            action: Action::SetContract,
            candidate_digest: None,
            replaces: None,
            contract_digest: Some(contract_digest.clone()),
            prior_contract_digest: Some(prior),
            policy_digest: None,
            prior_policy_digest: None,
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![StagedObject::text(
                contract_digest,
                candidate.to_canonical().to_owned(),
            )],
        )?;
        Ok(ProposeResponse { proposal })
    }

    fn propose_policy(
        &mut self,
        request: ProposePolicyRequest,
    ) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        let candidate = GatePolicy::parse(&request.policy).map_err(|err| {
            error(
                ErrorCode::InvalidRequest,
                format!("invalid gate policy: {err}"),
            )
        })?;
        if candidate.unit != request.unit {
            return Err(error(
                ErrorCode::InvalidRequest,
                "gate policy unit must equal the proposal unit",
            ));
        }
        let active = ctx.active_policy(&request.unit)?;
        let prior = active.digest();
        if prior.is_some() && candidate.revision != active.revision + 1 {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!("a revision must have revision {}", active.revision + 1),
            ));
        }
        let policy_digest = candidate
            .digest()
            .expect("parsed candidate gate policy has a digest");
        let proposal = Proposal {
            id: ctx.ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            action: Action::SetPolicy,
            candidate_digest: None,
            replaces: None,
            contract_digest: None,
            prior_contract_digest: None,
            policy_digest: Some(policy_digest.clone()),
            prior_policy_digest: Some(prior),
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![StagedObject::text(
                policy_digest,
                candidate.to_canonical().to_owned(),
            )],
        )?;
        Ok(ProposeResponse { proposal })
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        let ctx = self.open()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal = state.proposal().clone();
        let mut review = Vec::new();
        if !ctx.history.trusts(state.seq()) {
            review.push("UNAUTHENTICATED: this proposal is not in trusted history".into());
        }
        match proposal.action {
            Action::SetContract => review.extend(self.contract_review(&ctx, &proposal)?),
            Action::SetPolicy => review.extend(self.policy_review(&ctx, &proposal)?),
            Action::ReRecord => review.extend(self.rerecord_review(&ctx, &proposal)?),
        }
        Ok(ProposalResponse {
            proposal_digest: proposal.digest(),
            proposal,
            review,
        })
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        self.gate_with_options(request.unit, GateOptions::default())
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        let ctx = self.open()?;
        let units = ctx.status_units(request)?;
        let units = units
            .into_iter()
            .map(|discovered| {
                let mut reasons = Vec::new();
                let status = self.unit_status(&ctx, &discovered, Some(&mut reasons));
                let unit = discovered.id;
                let source = discovered.source;
                let contract = ctx.ledger.contract(&unit).map(|(digest, _)| digest.clone());
                if status != UnitStatus::NotSupported
                    && contract.is_none()
                    && let Some(digest) = ctx.ledger.untrusted_contract(&unit)
                {
                    reasons.push(format!("historical contract {digest} is unauthenticated"));
                }
                let policy = ctx.ledger.policy(&unit).map(|(digest, _)| digest.clone());
                if status != UnitStatus::NotSupported
                    && policy.is_none()
                    && let Some(digest) = ctx.ledger.untrusted_policy(&unit)
                {
                    reasons.push(format!("historical policy {digest} is unauthenticated"));
                }
                StatusEntry {
                    status,
                    reasons,
                    unauthenticated_decisions: ctx.ledger.unauthenticated(&unit),
                    contract_digest: contract,
                    policy_digest: policy,
                    unit,
                    source,
                }
            })
            .collect();
        Ok(StatusResponse { units })
    }

    fn confidence(&mut self, request: ConfidenceRequest) -> Result<ConfidenceResponse, ApiError> {
        self.confidence_in(request)
    }
}

impl UserDecisionApi for Kernel {
    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal_digest = state.proposal().digest();
        if request.proposal_digest != proposal_digest {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!("proposal {:?} changed; review it again", request.proposal),
            ));
        }
        if !ctx.history.trusts(state.seq()) {
            return Err(unauthenticated_history());
        }
        if state.is_decided() {
            return Err(error(
                ErrorCode::AlreadyDecided,
                format!("proposal {:?} already decided", request.proposal),
            ));
        }
        let proposal = state.proposal();
        if request.approve && !ctx.ledger.proposal_is_current(proposal) {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!(
                    "proposal {:?} is stale: the state it replaces changed; propose again",
                    request.proposal
                ),
            ));
        }
        let decision = Decision {
            proposal_digest,
            proposal: request.proposal,
            at: self.clock.now(),
        };
        let event = if request.approve {
            Event::Approve(decision.clone())
        } else {
            Event::Reject(decision.clone())
        };
        ctx.tx.commit(event, Vec::new())?;
        Ok(DecideResponse { decision })
    }

    fn recover(&mut self) -> Result<RecoverResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        let Some(reason) = ctx
            .history
            .recovery
            .filter(|_| ctx.history.trusted_from.is_none())
        else {
            return Err(error(
                ErrorCode::InvalidRequest,
                "local history is trusted; recovery is not needed",
            ));
        };
        ctx.tx.recover(self.clock.now())?;
        Ok(RecoverResponse { recovered: reason })
    }

    fn replace_snapshot(&mut self, request: SnapshotRequest) -> Result<SnapshotResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        if !ctx.session.is_snapshotted() {
            return Err(error(
                ErrorCode::InvalidRequest,
                "session was initialized with --no-snapshot; snapshot replacement is not applicable",
            ));
        }
        let Some(prior) = ctx.ledger.current_snapshot().map(str::to_owned) else {
            return Err(invalid(
                "snapshotted session has no active snapshot in history",
            ));
        };
        let replacement_count = ctx.ledger.snapshot_replacements() + 1;
        let event = SnapshotEvent {
            at: self.clock.now(),
            snapshot_digest: request.commit.snapshot_digest.clone(),
            replaces: Some(prior.clone()),
        };
        ctx.tx
            .commit(Event::Snapshot(event), request.commit.objects)?;
        Ok(SnapshotResponse {
            snapshot_digest: request.commit.snapshot_digest,
            replaces: prior,
            replacement_count,
        })
    }

    fn seal(&mut self, request: SealRequest) -> Result<SealResponse, ApiError> {
        self.require_user()?;
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        let (b0, b0_digest, revealed, _) = ctx.effective_baseline(&request.unit)?;
        let current_revision = self
            .original
            .revision(request.unit.clone(), discovered.source.clone())
            .map_err(|err| side_failure("original.revision", err))?;
        if current_revision != b0.revision {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "original revision {current_revision:?} does not match active baseline revision {:?}",
                    b0.revision
                ),
            ));
        }
        let mut pool = ctx.sealed_pool(&request.unit, &b0_digest)?;
        let mut known_ids: BTreeSet<String> = b0
            .scenarios
            .iter()
            .map(|s| s.scenario_id.clone())
            .chain(revealed.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.unspent.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.spent_ids.iter().cloned())
            .collect();
        let mut added = 0u64;
        let mut skipped_duplicates = 0u64;
        for entry in request.entries {
            let entry = entry.validate_and_canonicalize().map_err(|err| {
                error(
                    ErrorCode::InvalidRequest,
                    format!("invalid sealed entry: {err}"),
                )
            })?;
            self.check_observations(std::slice::from_ref(&entry.scenario))?;
            if known_ids.insert(entry.scenario.scenario_id.clone()) {
                pool.unspent.push(entry);
                added += 1;
            } else {
                skipped_duplicates += 1;
            }
        }
        if added > 0 {
            ctx.tx.put_private(
                sealed_pool_key(&request.unit, &b0_digest),
                pool.to_canonical(),
            )?;
        }
        Ok(SealResponse {
            unit: request.unit,
            baseline_digest: b0_digest,
            added,
            skipped_duplicates,
            remaining: pool.unspent.len() as u64,
        })
    }

    fn seal_info(&mut self, request: UnitRequest) -> Result<SealedPoolInfo, ApiError> {
        self.require_user()?;
        let ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        let (b0, b0_digest, revealed, _) = ctx.effective_baseline(&request.unit)?;
        let pool = ctx.sealed_pool(&request.unit, &b0_digest)?;
        let known_ids: BTreeSet<String> = b0
            .scenarios
            .iter()
            .map(|s| s.scenario_id.clone())
            .chain(revealed.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.unspent.iter().map(|e| e.scenario.scenario_id.clone()))
            .chain(pool.spent_ids.iter().cloned())
            .collect();
        Ok(SealedPoolInfo {
            unit: request.unit,
            source: discovered.source,
            baseline_digest: b0_digest,
            revision: b0.revision,
            scenarios: b0.scenarios,
            known_ids,
            remaining: pool.unspent.len() as u64,
        })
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

pub(crate) fn count_errors_checked_by_kind_only(
    report: &CompareReport,
    baseline: Option<&BaselineSet>,
    settings: CompareSettings,
) -> u64 {
    if settings.messages || settings.error_native {
        return 0;
    }
    let baseline_errors: BTreeSet<(&str, &str)> = baseline
        .into_iter()
        .flat_map(|set| &set.observations)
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
