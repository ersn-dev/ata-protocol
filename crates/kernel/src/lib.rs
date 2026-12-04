//! State machine and invariants.
//!
//! The only writer of migration state; the only place a unit becomes
//! `verified` (via the gate event). Knows no source or target language.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::compare::{
    Acceptance, Comparator, CompareReport, CompareRequest, Status as CaseStatus,
};
use ata_types::idl::{Idl, Unit};
use ata_types::json::digest;
use ata_types::protocol::{RoleError, RunCase, SourceRole, TargetRole};
use ata_types::state::{
    Action, Artifact, AuditEvent, Decision, DecisionEvent, DiscoverEvent, GateCounts, GateEvent,
    Proposal, RecordEntry, RecordEvent, Session, SigningKey, Store, StoreTransaction,
};
use ata_types::trace::{Observed, Trace};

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
        }
    }

    fn open_session(&self) -> Result<(Box<dyn StoreTransaction>, Session), ApiError> {
        let tx = self.store.lock()?;
        let session = tx
            .session()?
            .ok_or_else(|| error(ErrorCode::NoSession, "initialize a session first"))?;
        Ok((tx, session))
    }

    fn open(&self) -> Result<Context, ApiError> {
        let (tx, session) = self.open_session()?;
        let audit = tx.audit()?;
        Ok(Context { tx, session, audit })
    }

    fn record_from_source(&mut self, units: Vec<String>) -> Result<Vec<Trace>, ApiError> {
        let expected = units.clone();
        let returned = self
            .source
            .record(units)
            .map_err(|err| role("source.record", err))?;
        if returned.len() != expected.len() {
            return Err(error(
                ErrorCode::RoleFailure,
                "source.record did not return one trace per unit",
            ));
        }
        returned
            .into_iter()
            .zip(expected)
            .map(|(text, unit)| {
                let trace: Trace = text.parse().map_err(|err| {
                    error(
                        ErrorCode::RoleFailure,
                        format!("source.record returned an invalid trace: {err}"),
                    )
                })?;
                if trace.header.unit != unit {
                    return Err(error(
                        ErrorCode::RoleFailure,
                        format!(
                            "source.record returned trace for {:?}, expected {unit:?}",
                            trace.header.unit
                        ),
                    ));
                }
                Ok(trace)
            })
            .collect()
    }

    fn prepare(&mut self, unit: String) -> Result<String, ApiError> {
        self.target
            .prepare(unit)
            .map_err(|err| role("target.prepare", err))
    }

    fn replay(
        &mut self,
        unit: Unit,
        trace: Trace,
        revision: String,
        approvals: &Approvals<'_>,
    ) -> Result<Replay, ApiError> {
        let cases: Vec<_> = trace
            .cases
            .iter()
            .map(|case| RunCase {
                case_id: case.case_id(),
                args: case.args.clone(),
            })
            .collect();
        let expected: BTreeSet<_> = cases.iter().map(|case| case.case_id.clone()).collect();
        let observed = self
            .target
            .run(unit, revision, trace.header.observes.clone(), cases)
            .map_err(|err| role("target.run", err))?;
        let mut actual = BTreeMap::new();
        let mut exact = true;
        for Observed {
            case_id: id,
            observation,
        } in &observed
        {
            if actual
                .insert(id.clone(), Some(observation.digest()))
                .is_some()
            {
                actual.insert(id.clone(), None);
                exact = false;
            }
        }
        exact &= actual.keys().eq(expected.iter());
        let report = self.comparator.compare(CompareRequest {
            trace,
            observed,
            accepted: approvals
                .valid
                .iter()
                .map(|(accept, _)| accept.clone())
                .collect(),
        });
        let mut used = BTreeSet::new();
        let mut unverifiable_used = false;
        for case in &report.cases {
            let Some(Some(observed)) = actual.get(&case.case_id) else {
                continue;
            };
            if let Some((_, proposal)) = approvals.valid.iter().find(|(accept, _)| {
                accept.case_id == case.case_id && accept.observation_digest == *observed
            }) {
                if case.status == CaseStatus::Accepted {
                    used.insert(proposal.digest());
                }
            } else if case.status == CaseStatus::Mismatch
                && approvals.invalid.iter().any(|accept| {
                    accept.case_id == case.case_id && accept.observation_digest == *observed
                })
            {
                unverifiable_used = true;
            }
        }
        Ok(Replay {
            report,
            actual,
            exact,
            used,
            unverifiable_used,
        })
    }

    fn gate_steps(
        &mut self,
        unit: Unit,
        ctx: &Context,
        gate: &mut GateEvent,
    ) -> Result<(), ApiError> {
        let id = &unit.id;
        gate.trace_hash = ctx.trace_digest(id).map(str::to_owned);
        let baseline = ctx.baseline(id)?;
        gate.counts.cases = baseline.cases.len();
        let source_revision = self
            .source
            .revision(id.clone())
            .map_err(|err| role("source.revision", err))?;
        gate.source_revision = Some(source_revision.clone());
        if source_revision != baseline.header.revision {
            gate.reasons.push("stale source revision".into());
            return Ok(());
        }

        let original = self
            .record_from_source(vec![id.clone()])?
            .pop()
            .expect("one trace was requested");
        if original.to_canonical() != baseline.to_canonical() {
            gate.reasons
                .push("source recording is not reproducible".into());
            return Ok(());
        }

        let ledger = ctx.ledger()?;
        let approvals = ledger.accepts(
            id,
            gate.trace_hash.as_deref().expect("baseline is committed"),
        );
        let id = id.clone();
        let revision = self.prepare(id.clone())?;
        gate.target_revision = Some(revision.clone());
        let replay = self.replay(unit, baseline, revision.clone(), &approvals)?;
        gate.approvals_digest = GateEvent::approvals_digest(replay.used);
        for case in &replay.report.cases {
            match case.status {
                CaseStatus::Match => gate.counts.matched += 1,
                CaseStatus::Accepted => gate.counts.accepted += 1,
                CaseStatus::Mismatch => {}
            }
        }
        if !replay.exact || !replay.report.unexpected.is_empty() {
            gate.reasons
                .push("target did not return exactly one observation per baseline case".into());
        }
        if replay.report.cases.len() != gate.counts.cases
            || gate.counts.matched + gate.counts.accepted != gate.counts.cases
        {
            gate.reasons.push("unaccepted mismatches".into());
        }
        if !replay.report.stale_accepts.is_empty() {
            gate.reasons.push("stale accepts".into());
        }
        if replay.unverifiable_used {
            gate.reasons
                .push("unverifiable approval for a mismatch".into());
        }
        if !gate.reasons.is_empty() {
            return Ok(());
        }

        let mut required = self.target.required_checks();
        let mut checks = self
            .target
            .check(id.clone(), revision.clone())
            .map_err(|err| role("target.check", err))?;
        required.sort_unstable();
        checks.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        if required.windows(2).any(|pair| pair[0] == pair[1])
            || !checks.iter().map(|check| &check.id).eq(required.iter())
        {
            gate.reasons
                .push("target checks did not match the required check ids".into());
        } else {
            for check in checks.into_iter().filter(|check| !check.passed) {
                let detail = check
                    .detail
                    .as_deref()
                    .map_or_else(String::new, |detail| format!(": {detail}"));
                gate.reasons
                    .push(format!("check {:?} failed{detail}", check.id));
            }
        }
        if !gate.reasons.is_empty() {
            return Ok(());
        }

        let source_after = self
            .source
            .revision(id.clone())
            .map_err(|err| role("source.revision", err))?;
        let target_after = self
            .target
            .revision(id)
            .map_err(|err| role("target.revision", err))?;
        if source_after != source_revision {
            gate.reasons
                .push("source revision changed during gate".into());
        }
        if target_after != revision {
            gate.reasons
                .push("target revision changed during gate".into());
        }
        Ok(())
    }

    fn status_entry(
        &mut self,
        ctx: &Context,
        ledger: &Ledger,
        key: Option<&SigningKey>,
        unit: String,
    ) -> Result<StatusEntry, ApiError> {
        let unverifiable_decisions = ledger
            .proposals
            .iter()
            .filter(|p| p.proposal.unit == unit && p.unverifiable)
            .map(|p| p.proposal.id.clone())
            .collect();
        let mut result = StatusEntry {
            unit: unit.clone(),
            status: UnitStatus::Discovered,
            reasons: Vec::new(),
            unverifiable_decisions,
        };
        let baseline = match ctx.baseline(&unit) {
            Ok(baseline) => baseline,
            Err(err) if err.code == ErrorCode::NotRecorded => {
                result.reasons.push("no committed baseline".into());
                return Ok(result);
            }
            Err(err) if err.code == ErrorCode::InvalidStateFile => {
                result.reasons.push(err.to_string());
                return Ok(result);
            }
            Err(err) => return Err(err),
        };
        result.status = UnitStatus::Recorded;
        match self.source.revision(unit.clone()) {
            Ok(revision) if revision == baseline.header.revision => {}
            Ok(_) => result.reasons.push("stale source revision".into()),
            Err(err) => result
                .reasons
                .push(role("source.revision", err).to_string()),
        }
        let mut has_gate = false;
        let latest = ctx.audit.iter().rev().find_map(|event| match event {
            AuditEvent::Gate(gate) if gate.unit == unit => {
                has_gate = true;
                key.filter(|key| gate.authenticates(key)).map(|_| gate)
            }
            _ => None,
        });
        match latest {
            None if has_gate => result.reasons.push("unverifiable gate signature".into()),
            None => result.reasons.push("no signed gate".into()),
            Some(gate) if !gate.passed => result.reasons.extend(gate.reasons.iter().cloned()),
            Some(gate) => {
                if gate.trace_hash.as_deref() != ctx.trace_digest(&unit) {
                    result.reasons.push("baseline changed since gate".into());
                }
                if gate.source_revision.as_deref() != Some(&baseline.header.revision) {
                    result
                        .reasons
                        .push("source revision changed since gate".into());
                }
                match self.target.revision(unit) {
                    Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => {}
                    Ok(_) => result
                        .reasons
                        .push("target revision changed since gate".into()),
                    Err(err) => result
                        .reasons
                        .push(role("target.revision", err).to_string()),
                }
                if result.reasons.is_empty() {
                    result.status = UnitStatus::Verified;
                }
            }
        }
        Ok(result)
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
        let idl = self
            .source
            .discover()
            .map_err(|err| role("source.discover", err))?;
        let text = idl.to_canonical();
        let idl = text.parse().map_err(|err| {
            error(
                ErrorCode::RoleFailure,
                format!("source.discover returned an invalid IDL: {err}"),
            )
        })?;
        let event = DiscoverEvent {
            at: self.clock.now(),
            idl_hash: digest(&text),
        };
        ctx.tx.commit(AuditEvent::Discover(event), vec![text])?;
        Ok(DiscoverResponse { idl })
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        let mut ctx = self.open()?;
        let idl = ctx.idl()?;
        let units = request
            .units
            .unwrap_or_else(|| idl.units.iter().map(|unit| unit.id.clone()).collect());
        let known: BTreeSet<_> = idl.units.into_iter().map(|unit| unit.id).collect();
        let mut distinct = BTreeSet::new();
        let ledger = ctx.ledger()?;
        for unit in &units {
            if !known.contains(unit) {
                return Err(unknown(unit));
            }
            if !distinct.insert(unit) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!("duplicate requested unit {unit:?}"),
                ));
            }
            if let Some(hash) = ctx.trace_digest(unit) {
                ctx.baseline(unit)?;
                if !ledger.proposals.iter().any(|entry| {
                    entry.approved == Some(true)
                        && entry.proposal.action == Action::ReRecord
                        && entry.proposal.unit == *unit
                        && entry.proposal.trace_hash == hash
                }) {
                    return Err(error(
                        ErrorCode::BaselineExists,
                        format!(
                            "replacing the baseline for {unit:?} needs an authentic re-record approval"
                        ),
                    ));
                }
            }
        }
        if units.is_empty() {
            return Ok(RecordResponse {
                recorded: Vec::new(),
            });
        }
        let traces = self.record_from_source(units)?;
        let mut entries = Vec::with_capacity(traces.len());
        let mut contents = Vec::with_capacity(traces.len());
        let mut recorded = Vec::with_capacity(traces.len());
        for trace in traces {
            let revision = self
                .source
                .revision(trace.header.unit.clone())
                .map_err(|err| role("source.revision", err))?;
            if trace.header.revision != revision {
                return Err(error(
                    ErrorCode::RoleFailure,
                    "source.record trace revision disagrees with source.revision",
                ));
            }
            let text = trace.to_canonical();
            let unit = trace.header.unit;
            let trace_hash = digest(&text);
            contents.push(text);
            entries.push(RecordEntry {
                unit: unit.clone(),
                trace_hash: trace_hash.clone(),
            });
            recorded.push(RecordedUnit { unit, trace_hash });
        }
        let event = RecordEvent {
            at: self.clock.now(),
            traces: entries,
        };
        ctx.tx.commit(AuditEvent::Record(event), contents)?;
        Ok(RecordResponse { recorded })
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<Trace, ApiError> {
        let ctx = self.open()?;
        let unit = ctx.unit(&request.unit)?;
        ctx.baseline(&unit.id)
    }

    fn scaffold(&mut self, request: UnitRequest) -> Result<ScaffoldResponse, ApiError> {
        let ctx = self.open()?;
        let files = self
            .target
            .scaffold(ctx.unit(&request.unit)?)
            .map_err(|err| role("target.scaffold", err))?;
        Ok(ScaffoldResponse { files })
    }

    fn verify(&mut self, request: UnitRequest) -> Result<VerifyResponse, ApiError> {
        let ctx = self.open()?;
        let unit = ctx.unit(&request.unit)?;
        let trace = ctx.baseline(&unit.id)?;
        let ledger = ctx.ledger()?;
        let approvals = ledger.accepts(
            &unit.id,
            ctx.trace_digest(&unit.id).expect("baseline is committed"),
        );
        let target_revision = self.prepare(unit.id.clone())?;
        let replay = self.replay(unit, trace, target_revision.clone(), &approvals)?;
        Ok(VerifyResponse {
            target_revision,
            report: replay.report,
        })
    }

    fn propose(&mut self, request: ProposeRequest) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        let unit = ctx.unit(&request.unit)?;
        let trace = ctx.baseline(&unit.id)?;
        let trace_hash = ctx
            .trace_digest(&unit.id)
            .expect("baseline is committed")
            .to_owned();
        let ledger = ctx.ledger()?;
        let observation_digest = match (request.action, &request.case_id) {
            (Action::ReRecord, None) => None,
            (Action::Accept, Some(case_id)) => {
                let approvals = ledger.accepts(&unit.id, &trace_hash);
                let revision = self.prepare(unit.id.clone())?;
                let replay = self.replay(unit, trace, revision, &approvals)?;
                let mismatch =
                    replay.report.cases.iter().any(|case| {
                        case.case_id == *case_id && case.status == CaseStatus::Mismatch
                    });
                let observed = replay
                    .actual
                    .get(case_id)
                    .cloned()
                    .flatten()
                    .filter(|_| mismatch)
                    .ok_or_else(|| {
                        error(
                            ErrorCode::NoMismatch,
                            format!("no current mismatch with an observation for {case_id:?}"),
                        )
                    })?;
                Some(observed)
            }
            _ => {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    "case_id is required only for accept",
                ));
            }
        };
        let proposal = Proposal {
            id: ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            trace_hash,
            action: request.action,
            case_id: request.case_id,
            observation_digest,
            reason: request.reason,
        };
        ctx.tx
            .append_decision(DecisionEvent::Propose(proposal.clone()))?;
        Ok(ProposeResponse { proposal })
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        let (tx, _) = self.open_session()?;
        let ledger = Ledger::read(tx.decisions()?, None)?;
        let proposal = ledger.proposal(&request.proposal)?.proposal.clone();
        Ok(ProposalResponse {
            proposal_digest: proposal.digest(),
            proposal,
        })
    }

    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError> {
        let mut ctx = self.open()?;
        let ledger = ctx.ledger()?;
        let proposal = ledger.proposal(&request.proposal)?;
        let proposal_digest = proposal.proposal.digest();
        if request.proposal_digest != proposal_digest {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!("proposal {:?} changed; review it again", request.proposal),
            ));
        }
        if proposal.approved.is_some() {
            return Err(error(
                ErrorCode::AlreadyDecided,
                format!("proposal {:?} already decided", request.proposal),
            ));
        }
        let key = ctx.tx.signing_key(ctx.session.repo_id)?;
        let decision = Decision {
            proposal_digest,
            proposal: request.proposal,
            at: self.clock.now(),
            sig: None,
        };
        let event = if request.approve {
            DecisionEvent::Approve(decision)
        } else {
            DecisionEvent::Reject(decision)
        }
        .sign(&key);
        let (DecisionEvent::Approve(decision) | DecisionEvent::Reject(decision)) = &event else {
            unreachable!("a proposal was not constructed")
        };
        let decision = decision.clone();
        ctx.tx.append_decision(event)?;
        Ok(DecideResponse { decision })
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        let mut ctx = self.open()?;
        let unit = ctx.unit(&request.unit)?;
        let mut gate = GateEvent {
            unit: request.unit,
            at: String::new(),
            passed: false,
            trace_hash: None,
            source_revision: None,
            target_revision: None,
            approvals_digest: GateEvent::approvals_digest(BTreeSet::new()),
            counts: GateCounts::default(),
            reasons: Vec::new(),
            sig: None,
        };
        if let Err(err) = self.gate_steps(unit, &ctx, &mut gate) {
            gate.reasons.push(err.to_string());
        }
        gate.passed = gate.reasons.is_empty();
        gate.at = self.clock.now();
        let key = ctx.tx.signing_key(ctx.session.repo_id)?;
        let event = gate.sign(&key);
        ctx.tx.commit(AuditEvent::Gate(event.clone()), Vec::new())?;
        Ok(GateResponse { event })
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        let ctx = self.open()?;
        let units = match request.unit {
            Some(id) => vec![ctx.unit(&id)?.id],
            None => ctx.idl()?.units.into_iter().map(|unit| unit.id).collect(),
        };
        let key = ctx.tx.verification_key(ctx.session.repo_id.clone())?;
        let ledger = Ledger::read(ctx.tx.decisions()?, key.as_ref())?;
        let units = units
            .into_iter()
            .map(|unit| self.status_entry(&ctx, &ledger, key.as_ref(), unit))
            .collect::<Result<_, _>>()?;
        Ok(StatusResponse { units })
    }
}

struct Context {
    tx: Box<dyn StoreTransaction>,
    session: Session,
    audit: Vec<AuditEvent>,
}

impl Context {
    fn idl(&self) -> Result<Idl, ApiError> {
        let Some(event) = self.audit.iter().rev().find_map(|event| match event {
            AuditEvent::Discover(event) => Some(event),
            _ => None,
        }) else {
            return Ok(Idl { units: Vec::new() });
        };
        let text = self
            .tx
            .artifact(Artifact::Idl)?
            .ok_or_else(|| invalid("committed IDL is missing"))?;
        let idl: Idl = text
            .parse()
            .map_err(|err| invalid(format!("invalid committed IDL: {err}")))?;
        if digest(idl.to_canonical()) != event.idl_hash {
            return Err(invalid("committed IDL digest does not match the artifact"));
        }
        Ok(idl)
    }

    fn unit(&self, id: &str) -> Result<Unit, ApiError> {
        self.idl()?
            .units
            .into_iter()
            .find(|unit| unit.id == id)
            .ok_or_else(|| unknown(id))
    }

    fn trace_digest(&self, unit: &str) -> Option<&str> {
        self.audit.iter().rev().find_map(|event| match event {
            AuditEvent::Record(event) => event
                .traces
                .iter()
                .find(|entry| entry.unit == unit)
                .map(|entry| entry.trace_hash.as_str()),
            _ => None,
        })
    }

    fn baseline(&self, unit: &str) -> Result<Trace, ApiError> {
        let hash = self.trace_digest(unit).ok_or_else(|| {
            error(
                ErrorCode::NotRecorded,
                format!("no committed baseline for {unit:?}"),
            )
        })?;
        let text = self
            .tx
            .artifact(Artifact::Trace(unit.into()))?
            .ok_or_else(|| invalid(format!("committed trace for {unit:?} is missing")))?;
        let trace: Trace = text
            .parse()
            .map_err(|err| invalid(format!("invalid trace for {unit:?}: {err}")))?;
        if trace.header.unit != unit || trace.trace_hash() != hash {
            return Err(invalid(format!(
                "committed trace for {unit:?} does not match its audit event"
            )));
        }
        Ok(trace)
    }

    fn ledger(&self) -> Result<Ledger, ApiError> {
        let key = self.tx.verification_key(self.session.repo_id.clone())?;
        Ledger::read(self.tx.decisions()?, key.as_ref())
    }
}

struct ProposalState {
    proposal: Proposal,
    approved: Option<bool>,
    unverifiable: bool,
    unverifiable_approval: bool,
}

struct Ledger {
    proposals: Vec<ProposalState>,
}

#[derive(Default)]
struct Approvals<'a> {
    valid: Vec<(Acceptance, &'a Proposal)>,
    invalid: Vec<Acceptance>,
}

impl Ledger {
    fn read(events: Vec<DecisionEvent>, key: Option<&SigningKey>) -> Result<Self, ApiError> {
        let mut proposals: Vec<ProposalState> = Vec::new();
        let mut index = BTreeMap::new();
        for event in events {
            match &event {
                DecisionEvent::Propose(proposal) => {
                    if index.insert(proposal.id.clone(), proposals.len()).is_some() {
                        return Err(invalid(format!("duplicate proposal {:?}", proposal.id)));
                    }
                    proposals.push(ProposalState {
                        proposal: proposal.clone(),
                        approved: None,
                        unverifiable: false,
                        unverifiable_approval: false,
                    });
                }
                DecisionEvent::Approve(decision) | DecisionEvent::Reject(decision) => {
                    let Some(&idx) = index.get(&decision.proposal) else {
                        continue;
                    };
                    let entry = &mut proposals[idx];
                    let approve = matches!(event, DecisionEvent::Approve(_));
                    if key.is_some_and(|key| event.authenticates(key, &entry.proposal)) {
                        if entry.approved.is_none() {
                            entry.approved = Some(approve);
                        }
                    } else {
                        entry.unverifiable = true;
                        entry.unverifiable_approval |= approve;
                    }
                }
            }
        }
        Ok(Self { proposals })
    }

    fn proposal(&self, id: &str) -> Result<&ProposalState, ApiError> {
        self.proposals
            .iter()
            .find(|p| p.proposal.id == id)
            .ok_or_else(|| {
                error(
                    ErrorCode::UnknownProposal,
                    format!("unknown proposal {id:?}"),
                )
            })
    }

    fn accepts(&self, unit: &str, trace_hash: &str) -> Approvals<'_> {
        let mut approvals = Approvals::default();
        for entry in &self.proposals {
            let proposal = &entry.proposal;
            if proposal.action != Action::Accept
                || proposal.unit != unit
                || proposal.trace_hash != trace_hash
            {
                continue;
            }
            let acceptance = || Acceptance {
                case_id: proposal.case_id.clone().expect("accept has a case id"),
                observation_digest: proposal
                    .observation_digest
                    .clone()
                    .expect("accept has an observation digest"),
            };
            if entry.approved == Some(true) {
                approvals.valid.push((acceptance(), proposal));
            } else if entry.unverifiable_approval {
                approvals.invalid.push(acceptance());
            }
        }
        approvals
    }

    fn next_id(&self) -> String {
        let existing: BTreeSet<_> = self
            .proposals
            .iter()
            .map(|p| p.proposal.id.as_str())
            .collect();
        let next = self.proposals.len() + 1;
        (next..)
            .map(|n| format!("d-{n}"))
            .find(|id| !existing.contains(id.as_str()))
            .expect("finite log cannot exhaust proposal ids")
    }
}

struct Replay {
    report: CompareReport,
    actual: BTreeMap<String, Option<String>>,
    exact: bool,
    used: BTreeSet<String>,
    unverifiable_used: bool,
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

fn role(method: &str, err: RoleError) -> ApiError {
    error(ErrorCode::RoleFailure, format!("{method}: {}", err.message))
}
