//! State machine and invariants.
//!
//! The only writer of migration state; the only place a unit becomes `verified` (via the
//! gate event). Evidence is keyed by `(scenario_id, point)`; the kernel never interprets the
//! steps inside a scenario and knows no language, domain or execution shape.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{Comparator, CompareReport, CompareRequest};
use ata_types::contract::{Category, Contract, Segment};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
    validate_plain,
};
use ata_types::protocol::{Recording, RoleError, SourceRole, TargetRole};
use ata_types::scenario::{ExecutionReply, PointObservation, Scenario};
use ata_types::state::{
    Action, Decision, DiscoverEvent, Event, GateEvent, History, Proposal, RecordEntry, RecordEvent,
    Session, Store, StoreTransaction, original_observations, verification_context,
};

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
                BaselineSet::build(unit, revision, scenarios, reply)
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

    fn replay(
        &mut self,
        unit: &str,
        revision: String,
        baseline: &BaselineSet,
        contract: Contract,
    ) -> (Result<(), String>, Option<String>, CompareReport) {
        let run = self
            .target
            .run(unit.to_owned(), revision, baseline.scenarios.clone());
        let (status, records, reply) = match run {
            Ok(mut reply) => match record_text(&mut reply) {
                Ok(records) => (Ok(()), Some(records), Some(reply)),
                Err(err) => (
                    Err(format!("invalid port replay record: {err}")),
                    None,
                    None,
                ),
            },
            Err(err) => (Err(format!("target.run: {}", err.message)), None, None),
        };
        let report = self.comparator.compare(CompareRequest {
            plan: baseline.plan(),
            contract,
            reply,
        });
        (status, records, report)
    }

    fn gate_checks(&mut self, unit: &str, ctx: &Context, attempt: &mut Attempt) {
        let contract = match ctx.active_contract(unit) {
            Ok(contract) => contract,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(err.to_string());
            }
        };
        attempt.event.contract = contract.digest();
        let Some((_, baseline_digest)) = ctx.ledger.record(unit) else {
            attempt.reason("no trusted baseline for this scope");
            return;
        };
        let baseline = match ctx.baseline_set(baseline_digest) {
            Ok(set) => set,
            Err(err) => return attempt.reason(err.to_string()),
        };
        attempt.event.baseline = Some(baseline_digest.to_owned());
        if let Err(err) = self.check_observes(&baseline.scenarios) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let source_revision = match self.source.revision(unit.to_owned()) {
            Ok(revision) => revision,
            Err(err) => return attempt.reason(role("source.revision", err).to_string()),
        };
        attempt.event.source_revision = Some(source_revision.clone());
        if source_revision != baseline.revision {
            attempt.checks.bindings = "fail";
            return attempt.reason("stale original revision");
        }
        attempt.checks.bindings = "pass";

        // Bind the same original inputs; only approved exclusions relax observation equality.
        let mut sets = match self.record_original(
            vec![unit.to_owned()],
            Some(&mut attempt.original_observations),
        ) {
            Ok(sets) => sets,
            Err(err) => {
                attempt.checks.baseline_reproduction = "fail";
                return attempt.reason(err.to_string());
            }
        };
        let original = sets.pop().expect("one recording for one unit");
        if original.scope != baseline.scope
            || original.revision != baseline.revision
            || !original
                .scenarios
                .iter()
                .map(|scenario| &scenario.scenario_id)
                .eq(baseline
                    .scenarios
                    .iter()
                    .map(|scenario| &scenario.scenario_id))
        {
            attempt.checks.baseline_reproduction = "fail";
            return attempt.reason("original recording does not reproduce the baseline");
        }
        let reproduced = self.comparator.reproduce(CompareRequest {
            plan: baseline.plan(),
            contract: contract.clone(),
            reply: Some(ExecutionReply {
                observations: original.observations,
                failures: Vec::new(),
            }),
        });
        if !reproduced.complete() || !reproduced.no_mismatch() {
            attempt.checks.baseline_reproduction = "fail";
            attempt.warnings = reproduced.warnings;
            return attempt.reason("original recording does not reproduce the baseline");
        }
        attempt.checks.baseline_reproduction = "pass";

        let plan = json!({"arms": [{"kind": "visible", "points": baseline.plan().iter().map(|p| json!({
            "scenario_id": p.scenario_id, "point": p.point, "components": p.components,
        })).collect::<Vec<_>>()}]});
        attempt.plan = Some(canonical_json(&plan).expect("plan is canonicalizable"));
        let revision = match self.target.prepare(unit.to_owned()) {
            Ok(revision) => revision,
            Err(err) => {
                // The plan is frozen: report every planned point as not-run.
                attempt.report = Some(self.comparator.compare(CompareRequest {
                    plan: baseline.plan(),
                    contract,
                    reply: None,
                }));
                return attempt.reason(role("target.prepare", err).to_string());
            }
        };
        attempt.event.target_revision = Some(revision.clone());
        let (run, records, report) = self.replay(unit, revision.clone(), &baseline, contract);
        attempt.observations = Some(records.unwrap_or_else(|| "[]".into()));
        let reached = run.is_ok();
        if let Err(err) = run {
            attempt.reason(err);
        }
        if report.complete() {
            attempt.checks.completeness = "pass";
        } else {
            attempt.checks.completeness = "fail";
            attempt.reason(
                "port observations are incomplete: missing, unexpected or unusable records",
            );
        }
        attempt.checks.comparison = if !report.no_mismatch() {
            "fail"
        } else if reached {
            "pass"
        } else {
            "not-run"
        };
        if !report.no_mismatch() {
            attempt.reason("mismatches outside the approved contract");
        }
        if report.assertions() == 0 {
            attempt.reason("the report evaluates no behavioral assertion");
        }
        attempt.report = Some(report);
        if !attempt.reasons().is_empty() {
            return;
        }

        let mut required = self.target.identity().checks;
        match self.target.check(unit.to_owned(), revision.clone()) {
            Err(err) => return attempt.reason(role("target.check", err).to_string()),
            Ok(mut checks) => {
                required.sort_unstable();
                checks.sort_unstable_by(|left, right| left.id.cmp(&right.id));
                if required.windows(2).any(|pair| pair[0] == pair[1])
                    || !checks.iter().map(|check| &check.id).eq(required.iter())
                {
                    attempt.reason("target checks did not match the required check ids");
                } else {
                    for check in checks.into_iter().filter(|check| !check.passed) {
                        let detail = check
                            .detail
                            .as_deref()
                            .map_or_else(String::new, |detail| format!(": {detail}"));
                        attempt.reason(format!("check {:?} failed{detail}", check.id));
                    }
                }
            }
        }
        if !attempt.reasons().is_empty() {
            return;
        }
        match self.source.revision(unit.to_owned()) {
            Ok(after) if after == source_revision => {}
            Ok(_) => attempt.reason("original revision changed during gate"),
            Err(err) => attempt.reason(role("source.revision", err).to_string()),
        }
        match self.target.revision(unit.to_owned()) {
            Ok(after) if after == revision => {}
            Ok(_) => attempt.reason("target revision changed during gate"),
            Err(err) => attempt.reason(role("target.revision", err).to_string()),
        }
    }

    fn status_entry(&mut self, ctx: &Context, unit: String) -> StatusEntry {
        let mut result = StatusEntry {
            unit: unit.clone(),
            status: UnitStatus::Discovered,
            reasons: Vec::new(),
            unverifiable_decisions: ctx.ledger.unverifiable(&unit),
            contract: ctx.ledger.contract(&unit).map(|(digest, _)| digest.clone()),
        };
        if ctx.history.trusted_from.is_none()
            && let Some(reason) = ctx.history.recovery
        {
            result.reasons.push(reason.description().into());
        }
        let Some((record_seq, baseline_digest)) = ctx.ledger.record(&unit) else {
            if ctx.ledger.untrusted_record(&unit) {
                result
                    .reasons
                    .push("historical baseline is unauthenticated".into());
            } else {
                result.reasons.push("no trusted baseline".into());
            }
            return result;
        };
        let baseline = match ctx.baseline_set(baseline_digest) {
            Ok(set) => set,
            Err(err) => {
                result.reasons.push(err.to_string());
                return result;
            }
        };
        result.status = UnitStatus::Recorded;
        match self.source.revision(unit.clone()) {
            Ok(revision) if revision == baseline.revision => {}
            Ok(_) => result.reasons.push("stale original revision".into()),
            Err(err) => result
                .reasons
                .push(role("source.revision", err).to_string()),
        }
        match ctx.ledger.gate(&unit) {
            None => result.reasons.push("no authenticated gate".into()),
            Some((_, gate)) if !gate.passed => result.reasons.extend(gate.reasons.iter().cloned()),
            Some((seq, gate)) => {
                if record_seq >= seq || gate.baseline.as_deref() != Some(baseline_digest) {
                    result.reasons.push("baseline changed since gate".into());
                }
                let contract = ctx.ledger.contract(&unit);
                if contract.is_some_and(|(_, approved)| *approved >= seq)
                    || contract.map(|(digest, _)| digest) != gate.contract.as_ref()
                {
                    result.reasons.push("contract changed since gate".into());
                }
                if gate.source_revision.as_deref() != Some(&baseline.revision) {
                    result
                        .reasons
                        .push("original revision changed since gate".into());
                }
                if let Err(reason) = ctx.gate_evidence(gate) {
                    result.reasons.push(reason);
                }
                if gate.context != self.context_digest(&ctx.session, &unit) {
                    result
                        .reasons
                        .push("verification context changed since gate".into());
                }
                match self.target.revision(unit.clone()) {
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
        result
    }

    fn contract_review(&self, ctx: &Context, proposal: &Proposal) -> Result<Vec<String>, ApiError> {
        let candidate = ctx.contract_object(proposal.artifact())?;
        let prior = match proposal.prior_contract_digest.clone().flatten() {
            Some(digest) => Some(ctx.contract_object(&digest)?),
            None => None,
        };
        let mut review = vec![
            format!("scope: {}", proposal.unit),
            format!(
                "old contract: {}",
                proposal
                    .prior_contract_digest
                    .clone()
                    .flatten()
                    .unwrap_or_else(|| "none (initial adoption)".into())
            ),
            format!("new contract: {}", proposal.artifact()),
            format!("proposal: {}", proposal.digest()),
        ];
        let settings = candidate.compare;
        let old = prior
            .as_ref()
            .map_or(ata_types::contract::CompareSettings::default(), |p| {
                p.compare
            });
        review.push(format!(
            "compare settings: key_order {} -> {}, messages {} -> {}",
            old.key_order, settings.key_order, old.messages, settings.messages
        ));
        if old.key_order && !settings.key_order {
            review.push("relaxed: map key order is no longer compared".into());
        }
        if old.messages && !settings.messages {
            review.push("relaxed: error messages are no longer compared".into());
        }
        let before: BTreeMap<&str, &ata_types::contract::Rule> = prior
            .iter()
            .flat_map(|p| p.rules.iter().map(|r| (r.id.as_str(), r)))
            .collect();
        let describe = |rule: &ata_types::contract::Rule| {
            format!(
                "{} {}{}{}",
                rule.category.as_str(),
                rule.path.render(),
                rule.scenario.as_ref().map_or_else(
                    || " (every scenario declaring this point)".into(),
                    |s| format!(" in {s}")
                ),
                rule.expected_json
                    .as_ref()
                    .map_or_else(String::new, |e| format!(
                        " expecting {}",
                        canonical_json(e).expect("expectations are canonicalizable")
                    ))
            )
        };
        for rule in &candidate.rules {
            let change = match before.get(rule.id.as_str()) {
                None => "added",
                Some(old)
                    if old.path == rule.path
                        && old.scenario == rule.scenario
                        && old.category == rule.category
                        && old.expected_json == rule.expected_json =>
                {
                    continue;
                }
                Some(_) => "changed",
            };
            match before.get(rule.id.as_str()) {
                Some(old) => {
                    review.push(format!("changed rule {:?}:", rule.id));
                    review.push(format!("  old: {}", describe(old)));
                    review.push(format!("  new: {}", describe(rule)));
                    if old.category == Category::MustChange && rule.category == Category::OutOfScope
                    {
                        review.push(format!(
                            "weakened: rule {:?} turns an assertion into an exclusion",
                            rule.id
                        ));
                    }
                    if rule.path.covers(&old.path) && rule.path != old.path {
                        review.push(format!(
                            "widened: rule {:?} now selects an ancestor",
                            rule.id
                        ));
                    }
                    if old.scenario.is_some() && rule.scenario.is_none() {
                        review.push(format!(
                            "widened: rule {:?} no longer names one scenario",
                            rule.id
                        ));
                    }
                }
                None => review.push(format!("{change} rule {:?}: {}", rule.id, describe(rule))),
            }
            if rule.category == Category::OutOfScope {
                review.push(format!(
                    "warning: rule {:?} also exempts its selected locations from baseline reproduction",
                    rule.id
                ));
                match rule.path.segments.as_slice() {
                    [] => review.push(format!(
                        "warning: rule {:?} excludes a whole point",
                        rule.id
                    )),
                    [Segment::Component(_)]
                    | [Segment::Component(_), Segment::Ok | Segment::Error] => {
                        review.push(format!(
                            "warning: rule {:?} excludes a whole component or result branch",
                            rule.id
                        ))
                    }
                    _ => {}
                }
                if rule.scenario.is_none() {
                    review.push(format!(
                        "warning: rule {:?} covers every scenario at point {:?}",
                        rule.id, rule.path.point
                    ));
                }
            }
        }
        for (id, old) in before
            .iter()
            .filter(|(id, _)| !candidate.rules.iter().any(|r| r.id == **id))
        {
            review.push(format!(
                "removed rule {id:?}: {}{}",
                describe(old),
                if old.category == Category::MustChange {
                    " (weakened: the assertion is removed and the point returns to preserve)"
                } else {
                    ""
                }
            ));
        }
        if prior.is_none() {
            review.push(format!("full document: {}", candidate.to_canonical()));
        }
        Ok(review)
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
                contents.push(text);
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
                contents.push(text);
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
                        reason: if current.is_some() {
                            "replace the trusted baseline".into()
                        } else {
                            "first baseline publication in this scope after recovery".into()
                        },
                    };
                    let id = proposal.id.clone();
                    ctx.tx.commit(Event::Propose(proposal), vec![text])?;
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
        let files = self
            .target
            .scaffold(request.unit)
            .map_err(|err| role("target.scaffold", err))?;
        Ok(ScaffoldResponse { files })
    }

    fn verify(&mut self, request: UnitRequest) -> Result<VerifyResponse, ApiError> {
        let ctx = self.open()?;
        let unit = request.unit;
        ctx.unit(&unit)?;
        let baseline = ctx.trusted_baseline(&unit)?;
        self.check_observes(&baseline.scenarios)?;
        let contract = ctx.active_contract(&unit)?;
        let contract_digest = contract.digest();
        let target_revision = self
            .target
            .prepare(unit.clone())
            .map_err(|err| role("target.prepare", err))?;
        let (run, _, report) = self.replay(&unit, target_revision.clone(), &baseline, contract);
        run.map_err(|err| error(ErrorCode::RoleFailure, err))?;
        Ok(VerifyResponse {
            target_revision,
            baseline: baseline.digest(),
            contract: contract_digest,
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
        candidate
            .resolve_in(|scenario, point| {
                baseline
                    .as_ref()
                    .is_some_and(|b| b.declares(scenario, point))
            })
            .map_err(|err| error(ErrorCode::InvalidRequest, err))?;
        if let Some(baseline) = &baseline {
            check_expectations(&candidate, baseline)?;
        }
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
        let proposal = Proposal {
            id: ctx.ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            action: Action::SetContract,
            candidate: None,
            replaces: None,
            contract_digest: candidate.digest(),
            prior_contract_digest: Some(prior),
            reason: request.reason,
        };
        ctx.tx.commit(
            Event::Propose(proposal.clone()),
            vec![candidate.to_canonical().to_owned()],
        )?;
        Ok(ProposeResponse { proposal })
    }

    fn proposal(&mut self, request: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        let ctx = self.open()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal = state.proposal.clone();
        let mut review = Vec::new();
        if !ctx.history.trusts(state.seq) {
            review.push("UNAUTHENTICATED: this proposal is not in trusted history".into());
        }
        match proposal.action {
            Action::SetContract => review.extend(self.contract_review(&ctx, &proposal)?),
            Action::ReRecord => {
                let candidate: BaselineSet = ctx
                    .object(proposal.artifact())?
                    .parse()
                    .map_err(|err| invalid(format!("staged candidate: {err}")))?;
                review.push(format!(
                    "candidate {}: {} scenarios, {} points, original revision {}",
                    proposal.artifact(),
                    candidate.scenarios.len(),
                    candidate.observations.len(),
                    candidate.revision
                ));
                match ctx.ledger.record(&proposal.unit) {
                    Some((_, former)) => {
                        let former = ctx.baseline_set(former)?;
                        let old: BTreeMap<_, _> = former
                            .observations
                            .iter()
                            .map(|o| {
                                (
                                    (o.scenario_id.clone(), o.point.clone()),
                                    o.observation.to_json(),
                                )
                            })
                            .collect();
                        let changed = candidate
                            .observations
                            .iter()
                            .filter(|o| {
                                old.get(&(o.scenario_id.clone(), o.point.clone()))
                                    != Some(&o.observation.to_json())
                            })
                            .count();
                        review.push(format!(
                            "former baseline {}: {} points; {changed} candidate points differ or are new",
                            former.digest(),
                            former.observations.len()
                        ));
                    }
                    None if ctx.ledger.untrusted_record(&proposal.unit) => review.push(
                        "former baseline: present only in unauthenticated history (not trusted)"
                            .into(),
                    ),
                    None => review.push("former baseline: unavailable".into()),
                }
            }
        }
        Ok(ProposalResponse {
            proposal_digest: proposal.digest(),
            proposal,
            review,
        })
    }

    fn decide(&mut self, request: DecideRequest) -> Result<DecideResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let state = ctx.ledger.proposal(&request.proposal)?;
        let proposal_digest = state.proposal.digest();
        if request.proposal_digest != proposal_digest {
            return Err(error(
                ErrorCode::ProposalChanged,
                format!("proposal {:?} changed; review it again", request.proposal),
            ));
        }
        if !ctx.history.trusts(state.seq) {
            return Err(unverifiable_history());
        }
        if state.decided.is_some() {
            return Err(error(
                ErrorCode::AlreadyDecided,
                format!("proposal {:?} already decided", request.proposal),
            ));
        }
        let proposal = &state.proposal;
        let current = match proposal.action {
            Action::SetContract => {
                ctx.ledger.contract(&proposal.unit).map(|(d, _)| d.clone())
                    == proposal.prior_contract_digest.clone().flatten()
            }
            Action::ReRecord => {
                ctx.ledger.record(&proposal.unit).map(|(seq, _)| seq) == proposal.replaces.flatten()
            }
        };
        if request.approve && !current {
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
        Ok(RecoverResponse { reason })
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let unit = request.unit;
        if !ctx.units(true).contains(&unit) {
            return Err(unknown(&unit));
        }
        let mut attempt = Attempt::new(
            GateEvent {
                unit: unit.clone(),
                at: String::new(),
                passed: false,
                context: self.context_digest(&ctx.session, &unit),
                baseline: None,
                contract: None,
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
        let (event, objects, report) = attempt.finish(self.clock.now());
        ctx.tx.commit(Event::Gate(event.clone()), objects)?;
        Ok(GateResponse { event, report })
    }

    fn status(&mut self, request: StatusRequest) -> Result<StatusResponse, ApiError> {
        let ctx = self.open()?;
        let units = match request.unit {
            Some(id) => {
                ctx.unit(&id)?;
                vec![id]
            }
            None => ctx.units(false),
        };
        let units = units
            .into_iter()
            .map(|unit| {
                let mut status = self.status_entry(&ctx, unit);
                if status.contract.is_none()
                    && let Some(digest) = ctx.ledger.historical_contracts.get(&status.unit)
                {
                    status
                        .reasons
                        .push(format!("historical contract {digest} is unauthenticated"));
                }
                status
            })
            .collect();
        Ok(StatusResponse { units })
    }
}

/// Kernel check statuses of one gate attempt.
struct Checks {
    bindings: &'static str,
    baseline_reproduction: &'static str,
    completeness: &'static str,
    comparison: &'static str,
}

struct Attempt {
    event: GateEvent,
    checks: Checks,
    plan: Option<String>,
    observations: Option<String>,
    original_observations: Option<String>,
    contract_state: Json,
    warnings: Vec<String>,
    report: Option<CompareReport>,
}

impl Attempt {
    fn new(event: GateEvent, contract_state: Json) -> Self {
        Self {
            event,
            checks: Checks {
                bindings: "not-run",
                baseline_reproduction: "not-run",
                completeness: "not-run",
                comparison: "not-run",
            },
            plan: None,
            observations: None,
            original_observations: None,
            contract_state,
            warnings: Vec::new(),
            report: None,
        }
    }

    fn reason(&mut self, reason: impl Into<String>) {
        self.event.reasons.push(reason.into());
    }

    fn reasons(&self) -> &[String] {
        &self.event.reasons
    }

    /// Seal the attempt: the evidence report addresses the plan and replay records.
    fn finish(mut self, at: String) -> (GateEvent, Vec<String>, Option<CompareReport>) {
        let event = &mut self.event;
        event.passed = event.reasons.is_empty();
        event.at = at;
        event.plan = self.plan.as_deref().map(digest);
        event.observations = self.observations.as_deref().map(digest);
        let mut bound = serde_json_map();
        if let Some(baseline) = &event.baseline {
            bound.insert("baseline-set".into(), json!(baseline));
        }
        if let Some(contract) = &event.contract {
            bound.insert("contract".into(), json!(contract));
        }
        let checks = &self.checks;
        let mut report = json!({
            "schema": EVIDENCE_SCHEMA,
            "context": event.context,
            "passed": event.passed,
            "bound": bound,
            "contract": self.contract_state,
            "kernel_checks": {
                "bindings": checks.bindings,
                "baseline_reproduction": checks.baseline_reproduction,
                "completeness": checks.completeness,
                "comparison": checks.comparison,
            },
            "independence": {"fresh": false, "independent_generators": [], "execution_isolation": false},
            "items": [],
            "arms": self.report.iter().map(CompareReport::to_json).collect::<Vec<_>>(),
        });
        if let Some(plan) = &event.plan {
            report["arm_plan"] = json!(plan);
        }
        if let Some(observations) = &event.observations {
            report["port_observations"] = json!(observations);
        }
        if let Some(observations) = &self.original_observations {
            report["original_observations"] = json!(digest(observations));
        }
        if !event.reasons.is_empty() {
            report["reasons"] = json!(event.reasons);
        }
        if let Some(compare) = &self.report {
            event.counts = compare
                .counts()
                .into_iter()
                .map(|(status, n)| (status.to_owned(), n as u64))
                .collect();
        }
        if self.report.is_some() || !self.warnings.is_empty() {
            self.warnings
                .extend(self.report.iter().flat_map(|r| r.warnings.iter().cloned()));
            report["warnings"] = json!(self.warnings);
        }
        let report = canonical_json(&report).expect("report is canonicalizable");
        event.report = Some(digest(&report));
        let objects = [
            self.plan,
            self.observations,
            self.original_observations,
            Some(report),
        ]
        .into_iter()
        .flatten()
        .collect();
        (self.event, objects, self.report)
    }
}

fn record_text(reply: &mut ExecutionReply) -> Result<String, ata_types::value::DecodeError> {
    let mut text = String::from("[");
    for (index, record) in reply.observations.iter_mut().enumerate() {
        if index != 0 {
            text.push(',');
        }
        text.push_str(&record.take_received_canonical()?);
    }
    text.push(']');
    Ok(text)
}

fn validate_replay_records(text: &str) -> Result<(), String> {
    let json = parse_strict(text).map_err(|err| err.to_string())?;
    let records = json.as_array().ok_or("replay records must be an array")?;
    let mut canonical = String::from("[");
    for (index, record) in records.iter().enumerate() {
        let decoded = match record.get("schema") {
            // The host vetted any prototype schema alias on receipt.
            Some(schema) => PointObservation::from_json_with_schema(
                record,
                schema.as_str().ok_or("record schema must be a string")?,
            ),
            None => PointObservation::from_json(record, false),
        };
        if index != 0 {
            canonical.push(',');
        }
        canonical.push_str(
            &decoded
                .and_then(|mut record| record.take_received_canonical())
                .map_err(|err| err.to_string())?,
        );
    }
    canonical.push(']');
    if canonical != text {
        return Err("replay records are not canonical".into());
    }
    Ok(())
}

fn serde_json_map() -> ata_types::json::serde_json::Map<String, Json> {
    ata_types::json::serde_json::Map::new()
}

struct Context {
    tx: Box<dyn StoreTransaction>,
    session: Session,
    history: History,
    ledger: Ledger,
}

impl Context {
    fn require_trusted(&self) -> Result<(), ApiError> {
        self.history
            .trusted_from
            .map(|_| ())
            .ok_or_else(unverifiable_history)
    }

    /// Units of the latest trusted discovery. Read-only callers may fall back to the latest
    /// discovery in unauthenticated history (labelled through status reasons).
    fn units(&self, trusted_only: bool) -> Vec<String> {
        self.history
            .events
            .iter()
            .rev()
            .find_map(|line| match &line.event {
                Event::Discover(event)
                    if self.history.trusts(line.seq)
                        || (!trusted_only && self.history.trusted_from.is_none()) =>
                {
                    Some(event.units.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    fn unit(&self, id: &str) -> Result<(), ApiError> {
        if self.units(false).iter().any(|unit| unit == id) {
            Ok(())
        } else {
            Err(unknown(id))
        }
    }

    fn object(&self, address: &str) -> Result<String, ApiError> {
        self.tx
            .object(address.to_owned())?
            .ok_or_else(|| invalid(format!("committed object {address} is missing")))
    }

    fn baseline_set(&self, address: &str) -> Result<BaselineSet, ApiError> {
        let set: BaselineSet = self
            .object(address)?
            .parse()
            .map_err(|err| invalid(format!("invalid baseline set {address}: {err}")))?;
        Ok(set)
    }

    fn contract_object(&self, address: &str) -> Result<Contract, ApiError> {
        let text = self.object(address)?;
        let contract = Contract::parse(&text)
            .map_err(|err| invalid(format!("invalid stored contract {address}: {err}")))?;
        if contract.to_canonical() != text {
            return Err(invalid(format!(
                "stored contract {address} is not canonical"
            )));
        }
        Ok(contract)
    }

    /// Resolve the remaining evidence after status has checked the baseline.
    fn gate_evidence(&self, gate: &GateEvent) -> Result<(), String> {
        fn address(address: &Option<String>) -> Result<&str, String> {
            address
                .as_deref()
                .ok_or_else(|| "a passing gate does not address all of its evidence".into())
        }
        let object = |address: &str| {
            self.object(address)
                .map_err(|err| format!("gate evidence {address} cannot be resolved: {err}"))
        };
        if let Some(contract) = &gate.contract {
            self.contract_object(contract)
                .map_err(|err| err.to_string())?;
        }
        let plan = object(address(&gate.plan)?)?;
        let json = parse_strict(&plan).map_err(|err| err.to_string())?;
        validate_plain(&json)?;
        if canonical_json(&json)? != plan {
            return Err("gate plan is not canonical".into());
        }
        validate_replay_records(&object(address(&gate.observations)?)?)?;
        let report = gate
            .report
            .as_deref()
            .ok_or("a passing gate does not address its report")?;
        let text = object(report)?;
        let original = original_observations(&text)
            .map_err(|err| err.to_string())?
            .ok_or("a passing gate does not address its original replay records")?;
        validate_replay_records(&object(&original)?)?;
        Ok(())
    }

    fn trusted_baseline(&self, unit: &str) -> Result<BaselineSet, ApiError> {
        match self.ledger.record(unit) {
            Some((_, digest)) => {
                let set = self.baseline_set(digest)?;
                if set.scope != unit {
                    return Err(invalid(
                        "baseline set scope disagrees with its record event",
                    ));
                }
                Ok(set)
            }
            None if self.ledger.untrusted_record(unit) => Err(unverifiable_history()),
            None => Err(error(
                ErrorCode::NotRecorded,
                format!("no trusted baseline for {unit:?}"),
            )),
        }
    }

    fn active_contract(&self, unit: &str) -> Result<Contract, ApiError> {
        match self.ledger.contract(unit) {
            None => Ok(Contract::implicit(unit)),
            Some((address, _)) => {
                let contract = self.contract_object(address)?;
                if contract.scope != unit {
                    return Err(invalid(
                        "approved contract scope disagrees with its proposal",
                    ));
                }
                Ok(contract)
            }
        }
    }
}

struct ProposalState {
    proposal: Proposal,
    seq: u64,
    trusted: bool,
    decided: Option<(bool, u64)>,
    consumed: bool,
    unverifiable: bool,
}

/// Authority derived from the log: trusted records, approvals, active contracts, gates.
struct Ledger {
    proposals: Vec<ProposalState>,
    /// Latest trusted record per unit: (seq, baseline digest).
    records: BTreeMap<String, (u64, String)>,
    /// Units with a record anywhere in the log, trusted or not.
    any_record: BTreeSet<String>,
    /// Active approved contract per unit: (digest, approval seq).
    contracts: BTreeMap<String, (String, u64)>,
    /// Latest historical approval per unit; diagnostic only.
    historical_contracts: BTreeMap<String, String>,
    /// Latest trusted gate per unit.
    gates: BTreeMap<String, (u64, GateEvent)>,
}

impl Ledger {
    fn read(history: &History) -> Result<Self, ApiError> {
        let recovered = history.recovery.is_some();
        let mut ledger = Self {
            proposals: Vec::new(),
            records: BTreeMap::new(),
            any_record: BTreeSet::new(),
            contracts: BTreeMap::new(),
            historical_contracts: BTreeMap::new(),
            gates: BTreeMap::new(),
        };
        let mut index = BTreeMap::new();
        let mut historical_active = BTreeMap::new();
        for line in &history.events {
            let trusted = history.trusts(line.seq);
            match &line.event {
                Event::Propose(proposal) => {
                    if index
                        .insert(proposal.id.clone(), ledger.proposals.len())
                        .is_some()
                    {
                        return Err(invalid(format!("duplicate proposal {:?}", proposal.id)));
                    }
                    ledger.proposals.push(ProposalState {
                        proposal: proposal.clone(),
                        seq: line.seq,
                        trusted,
                        decided: None,
                        consumed: false,
                        unverifiable: false,
                    });
                }
                Event::Approve(decision) | Event::Reject(decision) => {
                    let approve = matches!(line.event, Event::Approve(_));
                    let Some(&idx) = index.get(&decision.proposal) else {
                        if trusted {
                            return Err(invalid("decision names an unknown proposal"));
                        }
                        continue;
                    };
                    let entry = &mut ledger.proposals[idx];
                    if !trusted {
                        let proposal = &entry.proposal;
                        if approve
                            && !entry.unverifiable
                            && proposal.action == Action::SetContract
                            && decision.proposal_digest == proposal.digest()
                            && historical_active.get(&proposal.unit)
                                == proposal
                                    .prior_contract_digest
                                    .as_ref()
                                    .and_then(Option::as_ref)
                        {
                            let digest = proposal.artifact().to_owned();
                            historical_active.insert(proposal.unit.clone(), digest.clone());
                            ledger
                                .historical_contracts
                                .insert(proposal.unit.clone(), digest);
                        }
                        entry.unverifiable = true;
                        continue;
                    }
                    if !entry.trusted
                        || decision.proposal_digest != entry.proposal.digest()
                        || entry.decided.is_some()
                    {
                        return Err(invalid(
                            "decision does not bind an undecided authenticated proposal",
                        ));
                    }
                    entry.decided = Some((approve, line.seq));
                    if approve && entry.proposal.action == Action::SetContract {
                        let unit = &entry.proposal.unit;
                        let prior = ledger.contracts.get(unit).map(|(d, _)| d.clone());
                        // Only a current approval activates the exact candidate.
                        if prior == entry.proposal.prior_contract_digest.clone().flatten() {
                            ledger.contracts.insert(
                                unit.clone(),
                                (entry.proposal.artifact().to_owned(), line.seq),
                            );
                        }
                    }
                }
                Event::Record(event) => {
                    for entry in &event.baselines {
                        ledger.any_record.insert(entry.unit.clone());
                        if !trusted {
                            continue;
                        }
                        let previous = ledger.records.get(&entry.unit).map(|(seq, _)| *seq);
                        match &entry.approval {
                            Some(id) => {
                                let proposal = index
                                    .get(id)
                                    .and_then(|&idx| ledger.proposals.get_mut(idx))
                                    .filter(|p| {
                                        p.allows_rerecord(&entry.unit, previous)
                                            && p.proposal.candidate.as_deref()
                                                == Some(&entry.baseline)
                                    })
                                    .ok_or_else(|| {
                                        invalid("invalid or reused re-record approval")
                                    })?;
                                proposal.consumed = true;
                            }
                            None if previous.is_some() || recovered => {
                                return Err(invalid(
                                    "baseline publication lacks the required approval",
                                ));
                            }
                            None => {}
                        }
                        ledger
                            .records
                            .insert(entry.unit.clone(), (line.seq, entry.baseline.clone()));
                    }
                }
                Event::Gate(gate) if trusted => {
                    ledger
                        .gates
                        .insert(gate.unit.clone(), (line.seq, gate.clone()));
                }
                Event::Recover(_) => historical_active.clear(),
                _ => {}
            }
        }
        Ok(ledger)
    }

    fn record(&self, unit: &str) -> Option<(u64, &str)> {
        self.records
            .get(unit)
            .map(|(seq, digest)| (*seq, digest.as_str()))
    }

    fn untrusted_record(&self, unit: &str) -> bool {
        self.any_record.contains(unit) && !self.records.contains_key(unit)
    }

    fn contract(&self, unit: &str) -> Option<(&String, &u64)> {
        self.contracts.get(unit).map(|(d, s)| (d, s))
    }

    fn contract_state(&self, unit: &str) -> Json {
        if let Some((digest, _)) = self.contract(unit) {
            json!({"state": "approved", "digest": digest})
        } else if let Some(digest) = self.historical_contracts.get(unit) {
            json!({"state": "unauthenticated", "digest": digest})
        } else {
            json!({"state": "none"})
        }
    }

    fn gate(&self, unit: &str) -> Option<(u64, &GateEvent)> {
        self.gates.get(unit).map(|(seq, gate)| (*seq, gate))
    }

    fn unverifiable(&self, unit: &str) -> Vec<String> {
        self.proposals
            .iter()
            .filter(|p| p.proposal.unit == unit && (p.unverifiable || !p.trusted))
            .map(|p| p.proposal.id.clone())
            .collect()
    }

    fn rerecord(&self, unit: &str, current: Option<u64>) -> Option<&Proposal> {
        self.proposals
            .iter()
            .find(|p| p.allows_rerecord(unit, current))
            .map(|p| &p.proposal)
    }

    fn pending_rerecord(
        &self,
        unit: &str,
        current: Option<u64>,
        candidate: &str,
    ) -> Option<&Proposal> {
        self.proposals
            .iter()
            .find(|p| {
                p.trusted
                    && p.decided.is_none()
                    && p.proposal.action == Action::ReRecord
                    && p.proposal.unit == unit
                    && p.proposal.replaces == Some(current)
                    && p.proposal.candidate.as_deref() == Some(candidate)
            })
            .map(|p| &p.proposal)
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

    fn next_id(&self) -> String {
        let existing: BTreeSet<_> = self
            .proposals
            .iter()
            .map(|p| p.proposal.id.as_str())
            .collect();
        (self.proposals.len() + 1..)
            .map(|n| format!("d-{n}"))
            .find(|id| !existing.contains(id.as_str()))
            .expect("finite log cannot exhaust proposal ids")
    }
}

impl ProposalState {
    fn allows_rerecord(&self, unit: &str, current: Option<u64>) -> bool {
        self.trusted
            && matches!(self.decided, Some((true, _)))
            && !self.consumed
            && self.proposal.action == Action::ReRecord
            && self.proposal.unit == unit
            && self.proposal.replaces == Some(current)
            && current.is_none_or(|seq| self.seq > seq)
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

/// ADR-020: a root expectation asserts exactly the declared components, and a component
/// selector must name a declared component, so an approved rule is satisfiable.
fn check_expectations(candidate: &Contract, baseline: &BaselineSet) -> Result<(), ApiError> {
    let plan = baseline.plan();
    for rule in &candidate.rules {
        let (Some(scenario), Some(expected)) = (&rule.scenario, &rule.expected) else {
            continue;
        };
        let Some(point) = plan
            .iter()
            .find(|p| p.scenario_id == *scenario && p.point == rule.path.point)
        else {
            continue;
        };
        if rule.path.segments.is_empty() && !expected.has_exactly(&point.components) {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "rule {:?}: a root expectation must have exactly the declared components {:?}",
                    rule.id, point.components
                ),
            ));
        }
        if let Some(Segment::Component(name)) = rule.path.segments.first()
            && !point.components.contains(name)
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "rule {:?}: component {name:?} is not declared at the point",
                    rule.id
                ),
            ));
        }
    }
    Ok(())
}
