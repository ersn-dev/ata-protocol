//! State machine and invariants.
//!
//! The only writer of migration state; the only place a unit becomes `verified` (via the
//! gate event). Evidence is keyed by `(scenario_id, point)`; the kernel never interprets the
//! steps inside a scenario and knows no language, domain or execution shape.

mod agent;
mod context;
mod gate;
mod ledger;
mod review;
mod scope;

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{Comparator, CompareReport, CompareRequest};
use ata_types::contract::Contract;
use ata_types::json::{digest, parse_strict, serde_json::Value as Json};
use ata_types::policy::GatePolicy;
use ata_types::protocol::{Recording, RoleError, SourceRole, TargetRole};
use ata_types::scenario::Scenario;
use ata_types::state::{
    Action, Decision, DiscoverEvent, Event, GateEvent, Proposal, RecordEntry, RecordEvent, Session,
    StagedObject, Store, verification_context,
};

pub use agent::sanitize_agent_error;
use context::Context;
use gate::{Attempt, is_digest, record_text, record_texts};

enum AgentHeldOut {
    None,
    Partitioned(BTreeSet<String>),
    Unpartitioned,
}

struct ReplayOutcome {
    status: Result<(), String>,
    full_records: Option<String>,
    public_records: Option<String>,
    visible_report: CompareReport,
    held_out_report: Option<CompareReport>,
}
use ledger::Ledger;
use scope::{combined_plan, combined_scenarios, validate_contract_in_scope};

/// Schema id of the gate report and evidence items.
pub const EVIDENCE_SCHEMA: &str = "urn:ata-protocol:schema:evidence:0";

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

/// Synchronous kernel over installed roles, comparison, storage, and a clock.
pub struct Kernel {
    source: Box<dyn SourceRole>,
    target: Box<dyn TargetRole>,
    comparator: Box<dyn Comparator>,
    store: Box<dyn Store>,
    clock: Box<dyn Clock>,
    agent_channel: bool,
}

impl Kernel {
    /// Construct with roles already bound to the repository and selected target workspace.
    pub fn new(
        source: Box<dyn SourceRole>,
        target: Box<dyn TargetRole>,
        comparator: Box<dyn Comparator>,
        store: Box<dyn Store>,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self {
            source,
            target,
            comparator,
            store,
            clock,
            agent_channel: false,
        }
    }

    /// Construct an agent-channel kernel already bound to review guards and projections.
    pub fn new_agent(
        source: Box<dyn SourceRole>,
        target: Box<dyn TargetRole>,
        comparator: Box<dyn Comparator>,
        store: Box<dyn Store>,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self {
            source,
            target,
            comparator,
            store,
            clock,
            agent_channel: true,
        }
    }
    fn verify_in<T>(
        &mut self,
        ctx: &Context,
        unit: &str,
        filter_for_agent: bool,
        metadata: impl FnOnce(Option<&BaselineSet>, &Contract, &str) -> T,
    ) -> Result<(T, CompareReport), ApiError> {
        let contract = ctx.active_contract(unit)?;
        let baseline = match ctx.ledger.record(unit) {
            Some(_) => Some(ctx.trusted_baseline(unit)?),
            None if ctx.ledger.untrusted_record(unit) => return Err(unverifiable_history()),
            None if ctx.history.recovery.is_some() => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!(
                        "no trusted baseline for {unit:?}; baseline-free verification is not eligible after recovery"
                    ),
                ));
            }
            None if contract.digest().is_some() && !contract.scenarios.is_empty() => None,
            None => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!("no trusted baseline for {unit:?}"),
                ));
            }
        };
        validate_contract_in_scope(&contract, baseline.as_ref())?;
        let held_out = if filter_for_agent {
            self.resolve_agent_held_out(
                ctx,
                unit,
                baseline.as_ref().map(BaselineSet::digest).as_deref(),
                &contract,
            )?
        } else {
            AgentHeldOut::None
        };
        let scenarios = combined_scenarios(baseline.as_ref(), &contract);
        self.check_observes(&scenarios)?;
        let revision = self
            .target
            .prepare(unit.to_owned())
            .map_err(|err| role("target.prepare", err))?;
        let metadata = metadata(baseline.as_ref(), &contract, &revision);
        let held_out_filter = match &held_out {
            AgentHeldOut::Partitioned(ids) => ids.clone(),
            _ => BTreeSet::new(),
        };
        let outcome = self.replay(
            unit,
            revision,
            &scenarios,
            baseline.as_ref(),
            contract,
            false,
            &held_out_filter,
        );
        outcome
            .status
            .map_err(|err| error(ErrorCode::RoleFailure, err))?;
        let report = match held_out {
            AgentHeldOut::None | AgentHeldOut::Partitioned(_) => outcome.visible_report,
            AgentHeldOut::Unpartitioned => CompareReport {
                arm_kind: "visible".into(),
                points: Vec::new(),
                unexpected: Vec::new(),
                failures: Vec::new(),
                unapplied: Vec::new(),
                warnings: Vec::new(),
            },
        };
        Ok((metadata, report))
    }

    fn resolve_agent_held_out(
        &self,
        ctx: &Context,
        unit: &str,
        baseline_digest: Option<&str>,
        contract: &Contract,
    ) -> Result<AgentHeldOut, ApiError> {
        let policy = ctx.active_policy(unit)?;
        if policy.held_out == 0 {
            return Ok(AgentHeldOut::None);
        }
        let Some((_, gate)) = ctx.ledger.gate(unit) else {
            return Ok(AgentHeldOut::Unpartitioned);
        };
        if gate.policy != policy.digest()
            || gate.contract != contract.digest()
            || gate.baseline.as_deref() != baseline_digest
        {
            return Ok(AgentHeldOut::Unpartitioned);
        }
        let Some(report_digest) = gate.report.as_deref() else {
            return Ok(AgentHeldOut::Unpartitioned);
        };
        let Some(hex) = report_digest.strip_prefix("sha256:") else {
            return Err(invalid("invalid gate report digest"));
        };
        let Some(bundle_text) = ctx.tx.get_private(format!("gate-{hex}"))? else {
            return Ok(AgentHeldOut::Unpartitioned);
        };
        let bundle = parse_strict(&bundle_text)
            .map_err(|err| invalid(format!("invalid private gate bundle: {err}")))?;
        let Some(ids) = bundle.get("held_out_ids").and_then(Json::as_array) else {
            return Err(invalid("invalid private gate bundle: missing held_out_ids"));
        };
        let mut held_out_ids = BTreeSet::new();
        for item in ids {
            let Some(id) = item.as_str().filter(|s| is_digest(s)) else {
                return Err(invalid(
                    "invalid private gate bundle: malformed held_out_ids entry",
                ));
            };
            if !held_out_ids.insert(id.to_owned()) {
                return Err(invalid(
                    "invalid private gate bundle: duplicate held_out_ids entry",
                ));
            }
        }
        if held_out_ids.len() as u64 != policy.held_out {
            return Err(invalid(
                "invalid private gate bundle: held_out_ids count does not match policy",
            ));
        }
        Ok(AgentHeldOut::Partitioned(held_out_ids))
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
        units: Vec<String>,
        mut replay_records: Option<&mut Option<String>>,
    ) -> Result<Vec<BaselineSet>, ApiError> {
        let expected = units.clone();
        let recordings = self
            .source
            .record(units)
            .map_err(|err| role("source.record", err))?;
        if recordings.len() != expected.len() {
            return Err(error(
                ErrorCode::RoleFailure,
                "source.record did not return one recording per unit",
            ));
        }
        recordings
            .into_iter()
            .zip(expected)
            .map(|(recording, unit)| {
                let Recording {
                    unit: recorded,
                    revision,
                    mut scenarios,
                    mut reply,
                } = recording;
                if recorded != unit {
                    return Err(error(
                        ErrorCode::RoleFailure,
                        format!("source.record returned {recorded:?}, expected {unit:?}"),
                    ));
                }
                if let Some(records) = replay_records.as_deref_mut() {
                    *records = Some(record_text(&mut reply).map_err(|err| {
                        error(
                            ErrorCode::RoleFailure,
                            format!("invalid original replay record: {err}"),
                        )
                    })?);
                }
                // Stored baselines revalidate scenario ids while decoding. Role-supplied
                // scenarios can be mutated after decoding, so recheck before using them.
                for scenario in &mut scenarios {
                    let canonical = Scenario::from_body(std::mem::take(&mut scenario.body))
                        .map_err(|err| {
                            error(
                                ErrorCode::RoleFailure,
                                format!("invalid original scenario: {err}"),
                            )
                        })?;
                    if canonical.scenario_id != scenario.scenario_id {
                        return Err(error(
                            ErrorCode::RoleFailure,
                            format!(
                                "original scenario {} does not match its body digest",
                                scenario.scenario_id
                            ),
                        ));
                    }
                    *scenario = canonical;
                }
                self.check_observes(&scenarios)?;
                scope::build_baseline(unit, revision, scenarios, reply)
                    .map_err(|err| error(ErrorCode::RoleFailure, err))
            })
            .collect()
    }

    fn check_observes(&self, scenarios: &[ata_types::scenario::Scenario]) -> Result<(), ApiError> {
        let supported = self.target.identity().observes;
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

    fn context_digest(&self, session: &Session, unit: &str) -> String {
        verification_context(
            unit,
            session,
            self.source.identity(),
            self.target.identity(),
        )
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
        held_out_ids: &BTreeSet<String>,
    ) -> ReplayOutcome {
        let run = self
            .target
            .run(unit.to_owned(), revision, scenarios.to_vec());
        let (status, full_records, public_records, reply) = match run {
            Ok(mut reply) => {
                let records = if capture {
                    record_texts(&mut reply, held_out_ids)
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
                        Err(format!("invalid port replay record: {err}")),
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
        if held_out_ids.is_empty() {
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
                held_out_report: None,
            }
        } else {
            let (visible_report, held_out_report) =
                self.compare_arms(plan, &contract, reply, held_out_ids);
            ReplayOutcome {
                status,
                full_records,
                public_records,
                visible_report,
                held_out_report: Some(held_out_report),
            }
        }
    }

    fn unit_status(
        &mut self,
        ctx: &Context,
        unit: &str,
        mut reasons: Option<&mut Vec<String>>,
    ) -> UnitStatus {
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
                && gate.baseline.is_none()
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
                    || contract.map(|(digest, _)| digest) != gate.contract.as_ref()
                {
                    reason(format_args!("contract changed since gate"));
                }
                let policy = ctx.ledger.policy(unit);
                if policy.is_some_and(|(_, approved)| *approved >= seq)
                    || policy.map(|(digest, _)| digest) != gate.policy.as_ref()
                {
                    reason(format_args!("policy changed since gate"));
                }
                if let Err(detail) = ctx.gate_evidence(gate) {
                    reason(format_args!("{detail}"));
                }
                if gate.context != self.context_digest(&ctx.session, unit) {
                    reason(format_args!("verification context changed since gate"));
                }
                match self.target.revision(unit.to_owned()) {
                    Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => {}
                    Ok(_) => reason(format_args!("target revision changed since gate")),
                    Err(err) => reason(format_args!(
                        "{}: target.revision: {}",
                        ErrorCode::RoleFailure.as_str(),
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
        let gate = ctx.ledger.gate(unit);
        if agent_only && !gate.is_some_and(|(_, gate)| gate.passed) {
            return UnitStatus::Recorded;
        }
        match self.source.revision(unit.to_owned()) {
            Ok(revision) if revision == baseline.revision => {}
            Ok(_) => reason(format_args!("stale original revision")),
            Err(err) => reason(format_args!(
                "{}: source.revision: {}",
                ErrorCode::RoleFailure.as_str(),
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
                if record_seq >= seq || gate.baseline.as_deref() != Some(baseline_digest) {
                    reason(format_args!("baseline changed since gate"));
                }
                let contract = ctx.ledger.contract(unit);
                if contract.is_some_and(|(_, approved)| *approved >= seq)
                    || contract.map(|(digest, _)| digest) != gate.contract.as_ref()
                {
                    reason(format_args!("contract changed since gate"));
                }
                let policy = ctx.ledger.policy(unit);
                if policy.is_some_and(|(_, approved)| *approved >= seq)
                    || policy.map(|(digest, _)| digest) != gate.policy.as_ref()
                {
                    reason(format_args!("policy changed since gate"));
                }
                if gate.source_revision.as_deref() != Some(&baseline.revision) {
                    reason(format_args!("original revision changed since gate"));
                }
                if let Err(detail) = ctx.gate_evidence(gate) {
                    reason(format_args!("{detail}"));
                }
                if gate.context != self.context_digest(&ctx.session, unit) {
                    reason(format_args!("verification context changed since gate"));
                }
                match self.target.revision(unit.to_owned()) {
                    Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => {}
                    Ok(_) => reason(format_args!("target revision changed since gate")),
                    Err(err) => reason(format_args!(
                        "{}: target.revision: {}",
                        ErrorCode::RoleFailure.as_str(),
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
        let session = tx.initialize(request.source, request.target, request.out)?;
        Ok(InitResponse { session })
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        self.require_agent_work(&ctx, |_| true)?;
        let units = self
            .source
            .discover()
            .map_err(|err| role("source.discover", err))?;
        let mut distinct = BTreeSet::new();
        if let Some(repeated) = units
            .iter()
            .find(|unit| unit.is_empty() || !distinct.insert(*unit))
        {
            return Err(error(
                ErrorCode::RoleFailure,
                format!("source.discover returned an empty or repeated unit {repeated:?}"),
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
        let units = request.units.unwrap_or_else(|| known.clone());
        let mut distinct = BTreeSet::new();
        if let Some(duplicate) = units.iter().find(|unit| !distinct.insert(*unit)) {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!("duplicate requested unit {duplicate:?}"),
            ));
        }
        if let Some(unit) = units.iter().find(|unit| !known.contains(unit)) {
            return Err(unknown(unit));
        }
        self.require_agent_work(&ctx, |pending| units.iter().any(|unit| unit == pending))?;
        let recovered = ctx.history.recovery.is_some();
        // Approved candidates are published as reviewed; others are recorded afresh.
        let mut approved = BTreeMap::new();
        let mut run = Vec::new();
        for unit in &units {
            let current = ctx.ledger.record(unit).map(|(seq, _)| seq);
            if (current.is_some() || recovered)
                && let Some(proposal) = ctx.ledger.rerecord(unit, current)
            {
                approved.insert(unit.clone(), proposal.clone());
                continue;
            }
            run.push(unit.clone());
        }
        let candidates = if run.is_empty() {
            Vec::new()
        } else {
            self.record_original(run.clone(), None)?
        };
        let mut fresh: BTreeMap<String, BaselineSet> = run.into_iter().zip(candidates).collect();
        let mut entries = Vec::new();
        let mut contents = Vec::new();
        let mut recorded = Vec::new();
        let mut pending = Vec::new();
        for unit in units {
            if let Some(proposal) = approved.remove(&unit) {
                let candidate = proposal
                    .candidate
                    .clone()
                    .expect("re-record has a candidate");
                let text = ctx.object(&candidate)?;
                text.parse::<BaselineSet>()
                    .map_err(|err| invalid(format!("staged candidate: {err}")))?;
                contents.push(StagedObject {
                    digest: candidate.clone(),
                    text,
                });
                entries.push(RecordEntry {
                    unit: unit.clone(),
                    baseline: candidate.clone(),
                    approval: Some(proposal.id.clone()),
                });
                recorded.push(RecordedUnit {
                    unit,
                    baseline: candidate,
                });
                continue;
            }
            let set = fresh.remove(&unit).expect("recorded unit");
            let text = set.to_canonical();
            let baseline = digest(&text);
            let current = ctx.ledger.record(&unit).map(|(seq, _)| seq);
            if current.is_none() && !recovered {
                contents.push(StagedObject {
                    digest: baseline.clone(),
                    text,
                });
                entries.push(RecordEntry {
                    unit: unit.clone(),
                    baseline: baseline.clone(),
                    approval: None,
                });
                recorded.push(RecordedUnit { unit, baseline });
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
                        candidate: Some(baseline.clone()),
                        replaces: Some(current),
                        contract_digest: None,
                        prior_contract_digest: None,
                        policy_digest: None,
                        prior_policy_digest: None,
                        reason: if current.is_some() {
                            "replace the trusted baseline".into()
                        } else {
                            "first baseline publication in this scope after recovery".into()
                        },
                    };
                    let id = proposal.id.clone();
                    ctx.tx.commit(
                        Event::Propose(proposal),
                        vec![StagedObject {
                            digest: baseline.clone(),
                            text,
                        }],
                    )?;
                    ctx.history = ctx.tx.history()?;
                    ctx.ledger = Ledger::read(&ctx.history)?;
                    id
                }
            };
            pending.push(PendingUnit {
                unit,
                proposal,
                candidate: baseline,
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
        ctx.unit(&request.unit)?;
        ctx.trusted_baseline(&request.unit)
    }

    fn scaffold(&mut self, request: UnitRequest) -> Result<ScaffoldResponse, ApiError> {
        let ctx = self.open()?;
        ctx.unit(&request.unit)?;
        self.require_agent_work(&ctx, |unit| unit == request.unit)?;
        let files = self
            .target
            .scaffold(request.unit)
            .map_err(|err| role("target.scaffold", err))?;
        Ok(ScaffoldResponse { files })
    }

    fn verify(&mut self, request: UnitRequest) -> Result<VerifyResponse, ApiError> {
        let ctx = self.open()?;
        ctx.unit(&request.unit)?;
        self.require_agent_work(&ctx, |unit| unit == request.unit)?;
        let filter_for_agent = self.agent_channel;
        let ((target_revision, baseline, contract), report) = self.verify_in(
            &ctx,
            &request.unit,
            filter_for_agent,
            |baseline, contract, revision| {
                (
                    revision.to_owned(),
                    baseline.map(BaselineSet::digest),
                    contract.digest(),
                )
            },
        )?;
        Ok(VerifyResponse {
            target_revision,
            baseline,
            contract,
            report,
        })
    }

    fn propose(&mut self, request: ProposeRequest) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        ctx.unit(&request.unit)?;
        let candidate = Contract::parse(&request.contract).map_err(|err| {
            error(
                ErrorCode::InvalidRequest,
                format!("invalid contract: {err}"),
            )
        })?;
        if candidate.scope != request.unit {
            return Err(error(
                ErrorCode::InvalidRequest,
                "contract scope must equal the proposal scope",
            ));
        }
        let baseline = ctx
            .ledger
            .record(&request.unit)
            .map(|(_, digest)| digest.to_owned());
        let baseline = baseline
            .map(|digest| ctx.baseline_set(&digest))
            .transpose()?;
        validate_contract_in_scope(&candidate, baseline.as_ref())?;
        let prior = ctx
            .ledger
            .contract(&request.unit)
            .map(|(digest, _)| digest.clone());
        if let Some(prior) = &prior {
            let active = ctx.contract_object(prior)?;
            if candidate.version != active.version + 1 {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!("a revision must have version {}", active.version + 1),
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
            candidate: None,
            replaces: None,
            contract_digest: Some(contract_digest.clone()),
            prior_contract_digest: Some(prior),
            policy_digest: None,
            prior_policy_digest: None,
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![StagedObject {
                digest: contract_digest,
                text: candidate.to_canonical().to_owned(),
            }],
        )?;
        Ok(ProposeResponse { proposal })
    }

    fn propose_policy(
        &mut self,
        request: ProposePolicyRequest,
    ) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        ctx.unit(&request.unit)?;
        let candidate = GatePolicy::parse(&request.policy).map_err(|err| {
            error(
                ErrorCode::InvalidRequest,
                format!("invalid gate policy: {err}"),
            )
        })?;
        if candidate.scope != request.unit {
            return Err(error(
                ErrorCode::InvalidRequest,
                "gate policy scope must equal the proposal scope",
            ));
        }
        let active = ctx.active_policy(&request.unit)?;
        let prior = active.digest();
        if prior.is_some() && candidate.version != active.version + 1 {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!("a revision must have version {}", active.version + 1),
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
            candidate: None,
            replaces: None,
            contract_digest: None,
            prior_contract_digest: None,
            policy_digest: Some(policy_digest.clone()),
            prior_policy_digest: Some(prior),
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![StagedObject {
                digest: policy_digest,
                text: candidate.to_canonical().to_owned(),
            }],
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
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let unit = request.unit;
        if !ctx.units(true).contains(&unit) {
            return Err(unknown(&unit));
        }
        self.require_agent_work(&ctx, |pending| pending == unit)?;
        let mut attempt = Attempt::new(
            GateEvent {
                unit: unit.clone(),
                at: String::new(),
                passed: false,
                context: self.context_digest(&ctx.session, &unit),
                baseline: None,
                contract: None,
                policy: None,
                source_revision: None,
                target_revision: None,
                plan: None,
                observations: None,
                report: None,
                counts: BTreeMap::new(),
                reasons: Vec::new(),
            },
            ctx.ledger.contract_state(&unit),
        );
        self.gate_checks(&unit, &ctx, &mut attempt);
        let (event, objects, report, private_bundle) = attempt.finish(self.clock.now());
        if let Some(bundle) = private_bundle {
            let report_digest = event
                .report
                .as_deref()
                .expect("gate report digest is always assigned");
            let private_key = format!("gate-{}", &report_digest[7..]);
            ctx.tx.put_private(private_key, bundle)?;
        }
        ctx.tx.commit(Event::Gate(event.clone()), objects)?;
        Ok(GateResponse { event, report })
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        let ctx = self.open()?;
        let units = ctx.status_units(request)?;
        let units = units
            .into_iter()
            .map(|unit| {
                let mut reasons = Vec::new();
                let status = self.unit_status(&ctx, &unit, Some(&mut reasons));
                let contract = ctx.ledger.contract(&unit).map(|(digest, _)| digest.clone());
                if contract.is_none()
                    && let Some(digest) = ctx.ledger.untrusted_contract(&unit)
                {
                    reasons.push(format!("historical contract {digest} is unauthenticated"));
                }
                let policy = ctx.ledger.policy(&unit).map(|(digest, _)| digest.clone());
                if policy.is_none()
                    && let Some(digest) = ctx.ledger.untrusted_policy(&unit)
                {
                    reasons.push(format!("historical policy {digest} is unauthenticated"));
                }
                StatusEntry {
                    status,
                    reasons,
                    unverifiable_decisions: ctx.ledger.unverifiable(&unit),
                    contract,
                    policy,
                    unit,
                }
            })
            .collect();
        Ok(StatusResponse { units })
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
            return Err(unverifiable_history());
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

fn unverifiable_history() -> ApiError {
    error(
        ErrorCode::UnverifiableHistory,
        "local history cannot be authenticated; the user must authorize recovery",
    )
}

fn role(method: &str, err: RoleError) -> ApiError {
    error(ErrorCode::RoleFailure, format!("{method}: {}", err.message))
}
