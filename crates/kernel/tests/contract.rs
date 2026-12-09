//! Kernel trust and comparison contracts over isolated in-memory roles and state.
//!
//! The roles are deliberately shape-free: the scenarios' steps are opaque action names and
//! the kernel sees only `(scenario_id, point)` keys, components and observation values.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ata_compare::BuiltinComparator;
use ata_kernel::Kernel;
use ata_types::api::*;
use ata_types::json::{digest, serde_json::json};
use ata_types::protocol::{Check, Recording, RoleError, RoleIdentity, SourceRole, TargetRole};
use ata_types::scenario::{ExecutionReply, Failure, Observation, PointObservation, Scenario};
use ata_types::state::*;

const UNIT: &str = "drafts";
const AT: &str = "2026-12-04T12:00:00Z";
const KEY: [u8; 32] = [14; 32];

#[derive(Default)]
struct Data {
    session: Option<Session>,
    objects: BTreeMap<String, String>,
    private: BTreeMap<String, String>,
    rng_counter: u64,
    log: Vec<LogEvent>,
    pin: Option<Head>,
    key_unavailable: bool,
    locked: bool,
}

#[derive(Clone, Default)]
struct MemoryStore(Rc<RefCell<Data>>);

struct Transaction(MemoryStore);

impl Store for MemoryStore {
    fn peek_session(&self) -> Result<Option<Session>, ApiError> {
        Ok(self.0.borrow().session.clone())
    }

    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError> {
        let mut data = self.0.borrow_mut();
        if data.locked {
            return Err(ApiError {
                code: ErrorCode::Locked,
                message: "held".into(),
            });
        }
        data.locked = true;
        Ok(Box::new(Transaction(self.clone())))
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.0.0.borrow_mut().locked = false;
    }
}

impl StoreTransaction for Transaction {
    fn session(&self) -> Result<Option<Session>, ApiError> {
        Ok(self.0.0.borrow().session.clone())
    }

    fn initialize(
        &mut self,
        source: RoleBinding,
        target: RoleBinding,
        out: String,
    ) -> Result<Session, ApiError> {
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            repo_id: "1".repeat(32),
            source,
            target,
            out,
        };
        self.0.0.borrow_mut().session = Some(session.clone());
        Ok(session)
    }

    fn object(&self, hash: String) -> Result<Option<String>, ApiError> {
        // Match the production store's content-addressed read semantics.
        if self
            .0
            .0
            .borrow()
            .objects
            .get(&hash)
            .is_some_and(|text| digest(text) != hash)
        {
            return Err(ApiError {
                code: ErrorCode::InvalidStateFile,
                message: "immutable object digest does not match its name".into(),
            });
        }
        Ok(self.0.0.borrow().objects.get(&hash).cloned())
    }

    fn history(&mut self) -> Result<History, ApiError> {
        let data = self.0.0.borrow();
        let key = SigningKey::new(KEY);
        History::verify(
            data.log.clone(),
            (!data.key_unavailable).then_some(&key),
            data.pin.clone(),
        )
    }

    fn recover(&mut self, at: String) -> Result<(), ApiError> {
        let history = self.history()?;
        let mut data = self.0.0.borrow_mut();
        let event = Event::Recover(RecoveryEvent {
            at,
            reason: history.recovery.unwrap(),
            replaces: data.pin.clone(),
        });
        let line = LogEvent::new(event, history.head(), &SigningKey::new(KEY))?;
        data.pin = Some(line.head());
        data.log.push(line);
        Ok(())
    }

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        let mut data = self.0.0.borrow_mut();
        for object in objects {
            assert_eq!(object.digest, digest(&object.text));
            data.objects.entry(object.digest).or_insert(object.text);
        }
        let log = LogEvent::new(
            event,
            data.log.last().map(LogEvent::head),
            &SigningKey::new(KEY),
        )?;
        let persisted: LogEvent = log.to_canonical().parse()?;
        data.pin = Some(persisted.head());
        data.log.push(persisted);
        Ok(log)
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError> {
        let mut data = self.0.0.borrow_mut();
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let counter = data.rng_counter;
            data.rng_counter += 1;
            let hash = digest(format!("memory-store-rng:{counter}"));
            let hex = &hash[7..];
            for chunk in hex.as_bytes().as_chunks::<2>().0 {
                if out.len() == len {
                    break;
                }
                let byte = u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 16).unwrap();
                out.push(byte);
            }
        }
        Ok(out)
    }

    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError> {
        if !ata_types::scenario::is_name(&key) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!("invalid private artifact key {key:?}"),
            });
        }
        self.0.0.borrow_mut().private.insert(key, content);
        Ok(())
    }

    fn get_private(&self, key: String) -> Result<Option<String>, ApiError> {
        if !ata_types::scenario::is_name(&key) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!("invalid private artifact key {key:?}"),
            });
        }
        Ok(self.0.0.borrow().private.get(&key).cloned())
    }
}

/// Point values: (status, id) per point name.
type Values = BTreeMap<String, (i64, String)>;

fn scenarios() -> Vec<Scenario> {
    let multi = json!({
        "steps": [{"action": "create"}, {"action": "publish"}, {"action": "read"}],
        "points": {
            "created": {"after_step": 0, "components": ["result"]},
            "rejected": {"after_step": 1, "components": ["result"]},
            "still": {"after_step": 2, "components": ["result"]}
        }
    });
    let single = json!({
        "steps": [{"action": "ping", "input": 1}],
        "points": {"pong": {"after_step": 0, "components": ["result"]}},
        "x-number": 1
    });
    vec![
        Scenario::from_body(multi).unwrap(),
        Scenario::from_body(single).unwrap(),
    ]
}

fn multi_id() -> String {
    scenarios()[0].scenario_id.clone()
}

fn original_values() -> Values {
    [
        ("created", 201, "req-1"),
        ("rejected", 500, "req-2"),
        ("still", 200, "req-3"),
        ("pong", 200, "req-1"),
    ]
    .into_iter()
    .map(|(point, status, id)| (point.to_owned(), (status, id.to_owned())))
    .collect()
}

/// A negative status stands for a program error whose message is `id`.
fn observation(status: i64, id: &str) -> Observation {
    if status < 0 {
        return Observation::from_json(
            &json!({"result": {"error": {"kind": "error", "message": id}}}),
        )
        .unwrap();
    }
    Observation::from_json(&json!({"result": {"ok": {"$map": [["status", status], ["id", id]]}}}))
        .unwrap()
}

fn reply(values: &Values, drop: Option<&str>) -> ExecutionReply {
    let mut reply = ExecutionReply::default();
    for scenario in scenarios() {
        for point in scenario.points() {
            if drop == Some(point.name.as_str()) {
                continue;
            }
            let (status, id) = &values[&point.name];
            reply.observations.push(PointObservation::new(
                scenario.scenario_id.clone(),
                point.name,
                observation(*status, id),
            ));
        }
    }
    reply
}

struct Source {
    revision: Rc<Cell<u8>>,
    values: Rc<RefCell<Values>>,
    rejected: Rc<RefCell<Option<Observation>>>,
    received: Rc<RefCell<Option<PointObservation>>>,
    scenario_change: Rc<Cell<ScenarioChange>>,
}

#[derive(Clone, Copy, Default)]
enum ScenarioChange {
    #[default]
    None,
    NumberSpelling,
    InputWithoutNewId,
}

impl SourceRole for Source {
    fn identity(&self) -> RoleIdentity {
        RoleIdentity {
            plugin: "test".into(),
            version: "1".into(),
            role: "original".into(),
            checks: Vec::new(),
            observes: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<String>, RoleError> {
        Ok(vec![UNIT.into()])
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        assert_eq!(unit, UNIT);
        Ok(self.revision.get().to_string())
    }

    fn record(&mut self, units: Vec<String>) -> Result<Vec<Recording>, RoleError> {
        assert_eq!(units, [UNIT]);
        let mut reply = reply(&self.values.borrow(), None);
        if let Some(observation) = self.rejected.borrow().as_ref() {
            reply
                .observations
                .iter_mut()
                .find(|o| o.point == "rejected")
                .unwrap()
                .observation = observation.clone();
        }
        if let Some(record) = self.received.borrow().as_ref() {
            reply.observations.retain(|item| item.point != record.point);
            reply.observations.push(record.clone());
        }
        let mut scenarios = scenarios();
        match self.scenario_change.get() {
            ScenarioChange::None => {}
            ScenarioChange::NumberSpelling => {
                scenarios[1].body["x-number"] = json!(1.0);
                scenarios[1].body["steps"][0]["input"] = json!({"$int":"1"});
            }
            ScenarioChange::InputWithoutNewId => {
                scenarios[1].body["steps"][0]["input"] = json!(2);
            }
        }
        Ok(vec![Recording {
            unit: UNIT.into(),
            revision: self.revision.get().to_string(),
            scenarios,
            reply,
        }])
    }
}

#[derive(Default, Clone)]
enum Port {
    #[default]
    Values,
    Drop(&'static str),
    Duplicate,
    Observation(&'static str, Observation),
    WireRecord(PointObservation),
    Fail,
    Crash,
}

struct Target {
    prepare_fails: Rc<Cell<bool>>,
    revision: Rc<Cell<u8>>,
    values: Rc<RefCell<Values>>,
    extra_port: Rc<RefCell<BTreeMap<(String, String), Observation>>>,
    port: Rc<RefCell<Port>>,
    check: Option<Check>,
}

impl TargetRole for Target {
    fn identity(&self) -> RoleIdentity {
        RoleIdentity {
            plugin: "test".into(),
            version: "1".into(),
            role: "port".into(),
            checks: self.check.iter().map(|check| check.id.clone()).collect(),
            observes: vec!["result".into()],
        }
    }
    fn scaffold(&mut self, _unit: String) -> Result<Vec<String>, RoleError> {
        Ok(Vec::new())
    }
    fn revision(&mut self, _unit: String) -> Result<String, RoleError> {
        Ok(self.revision.get().to_string())
    }
    fn prepare(&mut self, _unit: String) -> Result<String, RoleError> {
        if self.prepare_fails.get() {
            return Err(RoleError {
                message: "build failed".into(),
            });
        }
        Ok(self.revision.get().to_string())
    }
    fn run(
        &mut self,
        _unit: String,
        _revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, RoleError> {
        let extra = self.extra_port.borrow();
        let has_baseline = scenarios
            .first()
            .is_some_and(|s| s.scenario_id == multi_id());
        if !has_baseline {
            let mut out = ExecutionReply {
                observations: Vec::new(),
                failures: Vec::new(),
            };
            for scenario in &scenarios {
                for point in scenario.points() {
                    if let Some(obs) =
                        extra.get(&(scenario.scenario_id.clone(), point.name.clone()))
                    {
                        out.observations.push(PointObservation::new(
                            scenario.scenario_id.clone(),
                            point.name,
                            obs.clone(),
                        ));
                    }
                }
            }
            return Ok(out);
        }
        if extra.is_empty() {
            assert_eq!(scenarios.len(), 2, "inputs only, whole selection");
        }
        assert_eq!(scenarios[1].body["steps"][0]["input"], 1);
        let values = self.values.borrow();
        let mut out = match &*self.port.borrow() {
            Port::Values => reply(&values, None),
            Port::Drop(point) => reply(&values, Some(point)),
            Port::Duplicate => {
                let mut reply = reply(&values, None);
                reply.observations.push(reply.observations[0].clone());
                reply
            }
            Port::Observation(point, observation) => {
                let mut reply = reply(&values, None);
                reply
                    .observations
                    .iter_mut()
                    .find(|record| record.point == *point)
                    .unwrap()
                    .observation = observation.clone();
                reply
            }
            Port::WireRecord(record) => {
                let mut reply = reply(&values, None);
                reply.observations.retain(|item| item.point != record.point);
                reply.observations.push(record.clone());
                reply
            }
            Port::Fail => {
                let mut reply = reply(&values, None);
                reply.observations.retain(|o| o.scenario_id != multi_id());
                reply.failures.push(Failure {
                    scenario_id: multi_id(),
                    reason: "connection dropped".into(),
                });
                reply
            }
            Port::Crash => {
                return Err(RoleError {
                    message: "driver crashed".into(),
                });
            }
        };
        for scenario in scenarios.iter().skip(2) {
            for point in scenario.points() {
                if let Some(obs) = extra.get(&(scenario.scenario_id.clone(), point.name.clone())) {
                    out.observations.push(PointObservation::new(
                        scenario.scenario_id.clone(),
                        point.name,
                        obs.clone(),
                    ));
                }
            }
        }
        Ok(out)
    }
    fn check(&mut self, _unit: String, _revision: String) -> Result<Vec<Check>, RoleError> {
        Ok(self.check.iter().cloned().collect())
    }
}

struct Harness {
    kernel: Kernel,
    store: MemoryStore,
    original: Rc<RefCell<Values>>,
    original_rejected: Rc<RefCell<Option<Observation>>>,
    ported: Rc<RefCell<Values>>,
    extra_port: Rc<RefCell<BTreeMap<(String, String), Observation>>>,
    port: Rc<RefCell<Port>>,
    source_revision: Rc<Cell<u8>>,
    target_revision: Rc<Cell<u8>>,
    prepare_fails: Rc<Cell<bool>>,
    original_received: Rc<RefCell<Option<PointObservation>>>,
    scenario_change: Rc<Cell<ScenarioChange>>,
}

impl Harness {
    fn new() -> Self {
        Self::with_target_check(None)
    }

    fn with_target_check(check: Option<Check>) -> Self {
        let store = MemoryStore::default();
        let original = Rc::new(RefCell::new(original_values()));
        let original_rejected = Rc::new(RefCell::new(None));
        let ported = Rc::new(RefCell::new(original_values()));
        let extra_port = Rc::new(RefCell::new(BTreeMap::new()));
        let port = Rc::new(RefCell::new(Port::Values));
        let source_revision = Rc::new(Cell::new(1));
        let target_revision = Rc::new(Cell::new(1));
        let prepare_fails = Rc::new(Cell::new(false));
        let original_received = Rc::new(RefCell::new(None));
        let scenario_change = Rc::new(Cell::new(ScenarioChange::default()));
        let kernel = Kernel::new(
            Box::new(Source {
                revision: source_revision.clone(),
                values: original.clone(),
                rejected: original_rejected.clone(),
                received: original_received.clone(),
                scenario_change: scenario_change.clone(),
            }),
            Box::new(Target {
                prepare_fails: prepare_fails.clone(),
                revision: target_revision.clone(),
                values: ported.clone(),
                extra_port: extra_port.clone(),
                port: port.clone(),
                check,
            }),
            Box::new(BuiltinComparator),
            Box::new(store.clone()),
            Box::new(|| AT.to_owned()),
        );
        let mut harness = Self {
            kernel,
            store,
            original,
            original_rejected,
            ported,
            extra_port,
            port,
            source_revision,
            target_revision,
            prepare_fails,
            original_received,
            scenario_change,
        };
        harness
            .kernel
            .init(InitRequest {
                source: RoleBinding {
                    plugin: "test".into(),
                    role: "original".into(),
                },
                target: RoleBinding {
                    plugin: "test".into(),
                    role: "port".into(),
                },
                out: "out".into(),
            })
            .unwrap();
        harness.kernel.discover().unwrap();
        harness
    }

    fn record(&mut self) -> RecordResponse {
        self.kernel.record(RecordRequest { units: None }).unwrap()
    }

    fn gate(&mut self) -> GateResponse {
        self.kernel.gate(request()).unwrap()
    }

    fn status(&mut self) -> StatusEntry {
        self.kernel
            .status(StatusRequest { unit: None })
            .unwrap()
            .units
            .remove(0)
    }

    fn agent_status(&mut self) -> AgentUnitState {
        self.kernel
            .agent_status(StatusRequest {
                unit: Some(UNIT.into()),
            })
            .unwrap()
            .remove(0)
    }

    fn approve(&mut self, proposal: &str) {
        self.decide(proposal, true);
    }

    fn decide(&mut self, proposal: &str, approve: bool) {
        let reviewed = self
            .kernel
            .proposal(ProposalRequest {
                proposal: proposal.into(),
            })
            .unwrap();
        self.kernel
            .decide(DecideRequest {
                proposal: proposal.into(),
                proposal_digest: reviewed.proposal_digest,
                approve,
            })
            .unwrap();
    }

    fn propose(&mut self, contract: &str) -> Result<String, ApiError> {
        self.kernel
            .propose(ProposeRequest {
                unit: UNIT.into(),
                contract: contract.into(),
                reason: "test".into(),
            })
            .map(|response| response.proposal.id)
    }

    fn set_port(&mut self, point: &str, status: i64, id: &str) {
        self.ported
            .borrow_mut()
            .insert(point.into(), (status, id.into()));
    }
}

fn request() -> UnitRequest {
    UnitRequest { unit: UNIT.into() }
}

fn contract(version: u64, rules: serde_json::Value) -> String {
    json!({
        "schema": "urn:ata-protocol:schema:contract:0",
        "scope": UNIT,
        "version": version,
        "compare": {"key_order": true, "messages": false},
        "rules": rules,
    })
    .to_string()
}

fn p4_rules(expected_status: i64) -> serde_json::Value {
    json!({
        "status": {
            "category": "must-change",
            "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"status\"}"},
            "expected": {"result": {"ok": {"$map": [["status", expected_status]]}}}
        },
        "request-id": {
            "category": "out-of-scope",
            "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
        }
    })
}

fn statuses(report: &ata_types::compare::CompareReport, point: &str) -> Vec<&'static str> {
    report
        .points
        .iter()
        .find(|p| p.point == point)
        .unwrap()
        .outcomes
        .iter()
        .map(|o| o.status.as_str())
        .collect()
}

use ata_types::json::serde_json;

#[test]
fn agent_projection_only_marks_current_authenticated_proposals_for_review() {
    let mut h = Harness::new();
    h.record();
    assert!(!h.agent_status().review);

    let rejected = h.propose(&contract(1, p4_rules(421))).unwrap();
    assert!(h.agent_status().review);
    h.decide(&rejected, false);
    assert!(!h.agent_status().review);

    let accepted = h.propose(&contract(1, p4_rules(422))).unwrap();
    h.propose(&contract(1, p4_rules(423))).unwrap();
    h.approve(&accepted);
    assert!(!h.agent_status().review, "sibling contract is stale");

    let replacement = h.record().pending.remove(0);
    h.source_revision.set(2);
    h.record();
    assert!(h.agent_status().review);
    h.approve(&replacement.proposal);
    assert!(h.agent_status().review, "other replacement still pending");
    h.record();
    assert!(!h.agent_status().review, "other replacement is stale");

    h.propose(&contract(2, p4_rules(424))).unwrap();
    assert!(h.agent_status().review);
    // Losing local enrollment leaves the same undecided proposal unauthenticated.
    h.store.0.borrow_mut().key_unavailable = true;
    assert!(!h.agent_status().review);
}

#[test]
fn agent_projection_reports_only_the_latest_authenticated_gate_outcome() {
    let mut h = Harness::new();
    assert_eq!(h.agent_status().last_gate, None);
    h.record();
    assert!(h.gate().event.passed);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Verified);
    assert_eq!(status.last_gate, Some(true));
    h.source_revision.set(2);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.last_gate, Some(true), "not a freshness claim");
    let gate = h.gate().event;
    assert_eq!(gate.reasons, ["stale original revision"]);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.last_gate, Some(false));
    let payload = format!("{status:?}");
    assert!(!payload.contains(&gate.reasons[0]));
    assert!(!payload.contains(&gate.report.unwrap()));

    h.store.0.borrow_mut().key_unavailable = true;
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert_eq!(status.last_gate, None);
}

#[test]
fn agent_projection_keeps_visible_differences_without_raw_comparison_diagnostics() {
    let mut h = Harness::new();
    h.record();
    let approved = h.propose(&contract(1, p4_rules(500))).unwrap();
    h.approve(&approved);
    h.set_port("rejected", 422, "port-2");
    let user = h.kernel.verify(request()).unwrap();
    assert!(!user.report.warnings.is_empty());
    let agent = h.kernel.agent_verify(request()).unwrap();
    assert!(agent.warnings.is_empty());
    let point = agent.points.iter().find(|p| p.point == "rejected").unwrap();
    assert_eq!(point.scenario_id, multi_id());
    let diff = &point
        .outcomes
        .iter()
        .find(|outcome| outcome.category == ata_types::contract::Category::MustChange)
        .unwrap()
        .differences[0];
    assert_eq!(diff.path, "rejected:$.result.ok{\"status\"}");
    assert_eq!(diff.expected.as_deref(), Some("500"));
    assert_eq!(diff.actual.as_deref(), Some("422"));
    let text = agent.to_json().to_string();
    assert!(!text.contains(user.baseline.as_deref().unwrap()));
    assert!(!text.contains(user.contract.as_deref().unwrap()));

    *h.port.borrow_mut() = Port::Fail;
    assert_eq!(
        h.kernel.verify(request()).unwrap().report.failures[0].1,
        "connection dropped"
    );
    let agent = h.kernel.agent_verify(request()).unwrap();
    assert_eq!(
        statuses(&agent, "rejected"),
        ["missing", "missing", "missing"]
    );
    assert!(agent.failures.is_empty());

    let unknown_scenario = digest("not a planned scenario");
    *h.port.borrow_mut() = Port::WireRecord(PointObservation::new(
        unknown_scenario.clone(),
        "rejected".into(),
        observation(422, "port-2"),
    ));
    let agent = h.kernel.agent_verify(request()).unwrap();
    assert_eq!(
        agent.unexpected[0].kind,
        ata_types::compare::UnexpectedKind::Extra
    );
    assert!(!agent.complete());
    assert!(!agent.to_json().to_string().contains(&unknown_scenario));
}

#[test]
fn agent_projection_preserves_error_codes_without_disclosing_role_or_object_details() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline;
    for (prepare_fails, diagnostic) in [(true, "build failed"), (false, "driver crashed")] {
        h.prepare_fails.set(prepare_fails);
        *h.port.borrow_mut() = Port::Crash;
        assert!(
            h.kernel
                .verify(request())
                .unwrap_err()
                .message
                .contains(diagnostic)
        );
        let err = h.kernel.agent_verify(request()).unwrap_err();
        assert_eq!(err.code, ErrorCode::RoleFailure);
        assert!(!err.message.contains(diagnostic));
    }
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = h.kernel.agent_verify(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));
}

#[test]
fn one_and_multi_point_scenarios_share_the_gate_and_status_path() {
    let mut h = Harness::new();
    assert_eq!(h.record().recorded.len(), 1);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.report.unwrap();
    assert_eq!(report.points.len(), 4);
    assert_eq!(report.assertions(), 4);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn failed_named_target_check_refuses_an_otherwise_matching_port() {
    let mut h = Harness::with_target_check(Some(Check {
        id: "format".into(),
        passed: false,
        detail: Some("duplicate member in target output".into()),
    }));
    h.record();
    let gate = h.gate();
    assert_eq!(gate.event.counts["match"], 4);
    assert!(!gate.event.passed);
    assert_eq!(
        gate.event.reasons,
        ["check \"format\" failed: duplicate member in target output"]
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn must_change_meets_the_expectation_and_the_excluded_field_is_not_verified() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose(&contract(1, p4_rules(422))).unwrap();
    // A proposal alone has no authority: the 422 port still fails.
    h.set_port("rejected", 422, "port-2");
    assert!(!h.gate().event.passed);
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.report.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["out-of-scope", "meets-new-expectation", "match"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    // Baseline, expectation and port stay separate evidence sources.
    assert_eq!(
        point.baseline.as_ref().unwrap().to_json()["result"]["ok"]["$map"][0][1],
        500
    );
    assert_eq!(
        point.port.as_ref().unwrap().to_json()["result"]["ok"]["$map"][0][1],
        422
    );
    assert_eq!(
        point.outcomes[1].expectation.as_ref().unwrap()["result"]["ok"]["$map"][0][1],
        422
    );
    assert!(report.warnings.is_empty());
    assert_eq!(h.status().status, UnitStatus::Verified);
    // A port that still returns 500 is rejected at the selected path.
    h.set_port("rejected", 500, "port-2");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    assert_eq!(point.outcomes[1].status.as_str(), "mismatch");
    assert_eq!(
        point.outcomes[1].differences[0].path,
        "rejected:$.result.ok{\"status\"}"
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn an_expectation_equal_to_the_baseline_warns_without_changing_the_verdict() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose(&contract(1, p4_rules(500))).unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed);
    assert_eq!(gate.report.unwrap().warnings.len(), 1);
}

#[test]
fn a_gate_with_only_exclusions_cannot_pass() {
    let mut h = Harness::new();
    h.record();
    let rules = json!({
        "a": {"category": "out-of-scope", "selector": {"path": "created:$"}},
        "b": {"category": "out-of-scope", "selector": {"path": "rejected:$"}},
        "c": {"category": "out-of-scope", "selector": {"path": "still:$"}},
        "d": {"category": "out-of-scope", "selector": {"path": "pong:$.result"}},
    });
    let id = h.propose(&contract(1, rules)).unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r.contains("no behavioral assertion"))
    );
    assert_eq!(gate.report.unwrap().assertions(), 0);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn invalid_category_rules_and_out_of_scope_selectors_are_refused_at_proposal() {
    let mut h = Harness::new();
    h.record();
    let baseline_free = Scenario::from_body(json!({
        "steps": [{"action": "new_feature", "input": 42}],
        "points": {"newpt": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let bf_id = baseline_free.scenario_id.clone();

    // `may-differ` forbids root path and `expected`.
    for bad in [
        json!({"r": {"category": "may-differ", "selector": {"scenario": multi_id(), "path": "created:$"}}}),
        json!({"r": {
            "category": "may-differ",
            "selector": {"scenario": multi_id(), "path": "created:$.result"},
            "expected": {"result": {"ok": 1}}
        }}),
        // `new-requirement` requires scenario, root path, expected, and must not have a baseline.
        json!({"r": {
            "category": "new-requirement",
            "selector": {"path": "created:$"},
            "expected": {"result": {"ok": 1}}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": multi_id(), "path": "created:$.result"},
            "expected": {"result": {"ok": 1}}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": multi_id(), "path": "created:$"},
            "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"},
            "expected": {"result": {"ok": 42}}
        }}),
    ] {
        let err = h.propose(&contract(1, bad.clone())).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{bad}");
    }

    // `x-scenarios` cannot duplicate, overlap baselines, or lack a `new-requirement` rule.
    let mut dup: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"},
            "expected": {"result": {"ok": 42}}
        }}),
    ))
    .unwrap();
    dup["x-scenarios"] = json!([baseline_free.to_json(), baseline_free.to_json()]);
    assert_eq!(
        h.propose(&dup.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    let mut unused: serde_json::Value = serde_json::from_str(&contract(1, json!({}))).unwrap();
    unused["x-scenarios"] = json!([baseline_free.to_json()]);
    assert_eq!(
        h.propose(&unused.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    let mut overlaps_baseline: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": multi_id(), "path": "created:$"},
            "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}
        }}),
    ))
    .unwrap();
    overlaps_baseline["x-scenarios"] = json!([scenarios()[0].to_json()]);
    assert_eq!(
        h.propose(&overlaps_baseline.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    let unknown = json!({"r": {"category": "out-of-scope", "selector": {"scenario": multi_id(), "path": "nowhere:$"}}});
    assert_eq!(
        h.propose(&contract(1, unknown)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let overlapping = json!({
        "a": {"category": "out-of-scope", "selector": {"path": "created:$.result"}},
        "b": {"category": "out-of-scope", "selector": {"path": "created:$.result.ok"}},
    });
    assert_eq!(
        h.propose(&contract(1, overlapping)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
}

#[test]
fn contract_approval_binds_the_current_prior_and_revisions_invalidate_verdicts() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose(&contract(1, p4_rules(422))).unwrap();
    let rival = h.propose(&contract(1, json!({}))).unwrap();
    h.approve(&first);
    // The rival was proposed against no contract; that prior is no longer current.
    let reviewed = h
        .kernel
        .proposal(ProposalRequest {
            proposal: rival.clone(),
        })
        .unwrap();
    let err = h
        .kernel
        .decide(DecideRequest {
            proposal: rival,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProposalChanged);
    h.set_port("rejected", 422, "port-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    // Version must increment by one; a metadata-only revision still invalidates the gate.
    assert!(h.propose(&contract(3, p4_rules(422))).is_err());
    let mut revised: serde_json::Value = serde_json::from_str(&contract(2, p4_rules(422))).unwrap();
    revised["x-note"] = json!("metadata only");
    let second = h.propose(&revised.to_string()).unwrap();
    h.approve(&second);
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("contract changed"))
    );
}

#[test]
fn completeness_failures_are_missing_not_mismatches() {
    let mut h = Harness::new();
    h.record();
    for (port, expected) in [
        (Port::Drop("still"), vec!["missing"]),
        (Port::Fail, vec!["missing"]),
        (Port::Crash, vec!["not-run"]),
    ] {
        *h.port.borrow_mut() = port;
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report = gate.report.unwrap();
        assert_eq!(statuses(&report, "still"), expected);
        assert!(report.no_mismatch());
    }
    // The only point of a scenario silently omitted from a valid reply is missing.
    *h.port.borrow_mut() = Port::Drop("pong");
    let omitted = h.gate();
    assert!(!omitted.event.passed);
    let omitted = omitted.report.unwrap();
    assert_eq!(statuses(&omitted, "pong"), ["missing"]);
    assert_eq!(statuses(&omitted, "rejected"), ["match"]);
    assert!(omitted.no_mismatch());
    *h.port.borrow_mut() = Port::Duplicate;
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(gate.report.unwrap().unexpected.len(), 1);
}

#[test]
fn replay_uses_canonical_scenario_bodies_and_checks_their_ids() {
    let mut h = Harness::new();
    h.scenario_change.set(ScenarioChange::NumberSpelling);
    h.record();
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
}

#[test]
fn reproduction_refuses_a_changed_scenario_body_with_the_old_id() {
    let mut h = Harness::new();
    h.record();
    h.scenario_change.set(ScenarioChange::InputWithoutNewId);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|reason| reason.contains("does not match its body digest"))
    );
}

#[test]
fn reproduction_compares_the_same_received_record_it_publishes() {
    let mut h = Harness::new();
    h.record();
    let received = json!({
        "schema": ata_types::scenario::SCHEMA,
        "scenario_id": multi_id(),
        "point": "rejected",
        "observation": observation(500, "drifted").to_json()
    });
    let mut record = PointObservation::from_json(&received, true).unwrap();
    record.observation = observation(500, "req-2");
    *h.original_received.borrow_mut() = Some(record);
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = report_object(&h, &gate.event);
    assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
    let address = report["original_observations"].as_str().unwrap();
    let records: Vec<serde_json::Value> =
        serde_json::from_str(&h.store.0.borrow().objects[address]).unwrap();
    assert_eq!(records.last().unwrap(), &received);
}

#[test]
fn replay_artifacts_retain_both_wire_envelopes_and_normalize_values() {
    let mut h = Harness::new();
    h.record();
    let received = json!({
        "schema": ata_types::scenario::SCHEMA,
        "scenario_id": multi_id(),
        "point": "rejected",
        "observation": {"result": {"ok": {"$map": [[{"$string": "status"}, {"$int": "500"}], ["id", "req-2"]]}, "x-result": {"$int":"007"}}},
        "x-record": {"producer": "driver"}
    });
    *h.original_received.borrow_mut() = Some(PointObservation::from_json(&received, true).unwrap());
    let mut port = received.clone();
    port["x-record"]["producer"] = json!("port-driver");
    *h.port.borrow_mut() = Port::WireRecord(PointObservation::from_json(&port, true).unwrap());
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = report_object(&h, &gate.event);
    let original_address = report["original_observations"].as_str().unwrap();
    let port_address = report["port_observations"].as_str().unwrap();
    let store = h.store.0.borrow();
    for (address, mut expected) in [(original_address, received), (port_address, port)] {
        let records: Vec<serde_json::Value> =
            serde_json::from_str(&store.objects[address]).unwrap();
        assert_eq!(
            records
                .iter()
                .map(|r| r["point"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["created", "still", "pong", "rejected"]
        );
        expected["observation"]["result"]["ok"]["$map"][0] = json!(["status", 500]);
        assert_eq!(records.last().unwrap(), &expected);
    }
    drop(store);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn only_an_approved_exclusion_relaxes_reproduction() {
    for (category, expected) in [
        (None, false),
        (Some("must-change"), false),
        (Some("out-of-scope"), true),
    ] {
        let mut h = Harness::new();
        let baseline = h.record().recorded[0].baseline.clone();
        if let Some(category) = category {
            let mut rule = json!({
                "category": category,
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            });
            if category == "must-change" {
                rule["expected"] = json!({"result": {"ok": {"$map": [["id", "port-2"]]}}});
            }
            let rules = json!({"request-id": rule});
            let id = h.propose(&contract(1, rules)).unwrap();
            h.approve(&id);
            h.set_port("rejected", 500, "port-2");
            let initial = h.gate();
            assert!(initial.event.passed);
            assert_eq!(
                statuses(&initial.report.unwrap(), "rejected")[0],
                if category == "must-change" {
                    "meets-new-expectation"
                } else {
                    "out-of-scope"
                }
            );
        }
        h.original
            .borrow_mut()
            .insert("rejected".into(), (500, "req-9".into()));
        let gate = h.gate();
        assert_eq!(
            gate.event.passed, expected,
            "{category:?}: {:?}",
            gate.event.reasons
        );
        let signed = report_object(&h, &gate.event);
        assert_eq!(
            signed["kernel_checks"]["baseline_reproduction"],
            if expected { "pass" } else { "fail" }
        );
        assert_eq!(gate.event.baseline.as_deref(), Some(baseline.as_str()));
        let replay_address = signed["original_observations"].as_str().unwrap();
        let mut store = h.store.0.borrow_mut();
        let replay: serde_json::Value =
            serde_json::from_str(&store.objects[replay_address]).unwrap();
        let recorded: serde_json::Value = serde_json::from_str(&store.objects[&baseline]).unwrap();
        let field = |records: &serde_json::Value| {
            records[1]["observation"]["result"]["ok"]["$map"][1][1].clone()
        };
        assert_eq!(field(&replay), "req-9");
        assert_eq!(field(&recorded["observations"]), "req-2");
        if expected {
            store.objects.remove(replay_address);
            drop(store);
            assert_eq!(h.status().status, UnitStatus::Recorded);
        } else {
            assert!(gate.event.observations.is_none());
        }
    }
}

#[test]
fn an_exclusion_ambiguous_on_either_original_side_grants_nothing() {
    for ambiguous_baseline in [false, true] {
        let mut h = Harness::new();
        if ambiguous_baseline {
            *h.original_rejected.borrow_mut() = Some(ambiguous_status());
        }
        h.record();
        let id = h
            .propose(&contract(
                1,
                json!({"status": {
                    "category": "out-of-scope",
                    "selector": {"path": "rejected:$.result.ok{\"status\"}"}
                }}),
            ))
            .unwrap();
        h.approve(&id);
        *h.original_rejected.borrow_mut() = (!ambiguous_baseline).then(ambiguous_status);
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report = report_object(&h, &gate.event);
        assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
        assert!(
            report["warnings"][0]
                .as_str()
                .unwrap()
                .contains("does not resolve uniquely")
        );
        assert!(gate.event.observations.is_none());
    }
}

#[test]
fn an_unreadable_approved_contract_is_a_state_failure_not_the_default() {
    for corrupt in [false, true] {
        let mut h = Harness::new();
        h.record();
        let id = h.propose(&contract(1, json!({}))).unwrap();
        h.approve(&id);
        let address = h.status().contract.unwrap();
        if corrupt {
            h.store
                .0
                .borrow_mut()
                .objects
                .insert(address.clone(), "{}".into());
        } else {
            h.store.0.borrow_mut().objects.remove(&address);
        }
        assert_eq!(
            h.kernel.verify(request()).unwrap_err().code,
            ErrorCode::InvalidStateFile
        );
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(gate.event.contract.is_none());
        let report = report_object(&h, &gate.event);
        assert_eq!(
            report["contract"],
            json!({"state": "approved", "digest": address})
        );
        assert!(report["bound"].get("contract").is_none());
        assert_eq!(report["kernel_checks"]["bindings"], "fail");
        assert_eq!(report["kernel_checks"]["baseline_reproduction"], "not-run");
    }
}

#[test]
fn an_unresolved_exclusion_is_listed_on_the_signed_arm() {
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose(&contract(
            1,
            json!({"unused": {
                "category": "out-of-scope",
                "selector": {"path": "rejected:$.result.ok{\"absent\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed);
    let report = report_object(&h, &gate.event);
    assert_eq!(report["arms"][0]["unapplied"], json!(["unused"]));
    assert_eq!(statuses(&gate.report.unwrap(), "rejected"), ["match"]);
}

#[test]
fn replacing_a_baseline_requires_approval_even_for_identical_content() {
    let mut h = Harness::new();
    let first = h.record().recorded[0].baseline.clone();
    let staged = h.record();
    assert!(staged.recorded.is_empty());
    assert_eq!(staged.pending[0].candidate, first);
    // Recording again reuses the pending proposal instead of minting another.
    assert_eq!(h.record().pending[0].proposal, staged.pending[0].proposal);
    assert!(h.gate().event.passed);
    h.approve(&staged.pending[0].proposal);
    let published = h.record();
    assert_eq!(published.recorded[0].baseline, first);
    // An intervening publication invalidates the gate even with identical bytes.
    assert!(
        h.status()
            .reasons
            .iter()
            .any(|r| r.contains("baseline changed"))
    );
    // The approval was consumed.
    assert!(!h.record().pending.is_empty());
}

#[test]
fn unverifiable_history_refuses_writes_and_recovery_needs_baseline_approval() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose(&contract(1, p4_rules(422))).unwrap();
    h.approve(&id);
    h.set_port("rejected", 422, "port-2");
    let gate = h.gate();
    assert!(gate.event.passed);
    let historical = gate.event.contract.unwrap();
    // Roll back the last line (the passing gate) while the external pin stays.
    h.store.0.borrow_mut().log.pop();
    for err in [
        h.kernel.discover().unwrap_err(),
        h.kernel.record(RecordRequest { units: None }).unwrap_err(),
        h.kernel.gate(request()).unwrap_err(),
        h.propose(&contract(1, json!({}))).unwrap_err(),
        h.kernel.baseline(request()).unwrap_err(),
    ] {
        assert_eq!(err.code, ErrorCode::UnverifiableHistory);
    }
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert!(status.reasons.iter().any(|r| r.contains("rolled back")));
    assert_eq!(
        h.kernel.recover().unwrap().recovered,
        RecoveryReason::Rollback
    );
    assert_eq!(
        h.kernel.recover().unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    // Recovery neither keeps the scope list, nor elects a baseline, nor activates a contract.
    assert_eq!(
        h.kernel
            .record(RecordRequest {
                units: Some(vec![UNIT.into()])
            })
            .unwrap_err()
            .code,
        ErrorCode::UnknownUnit
    );
    h.kernel.discover().unwrap();
    let staged = h.record();
    assert!(
        staged.recorded.is_empty(),
        "first publication after recovery needs approval"
    );
    assert_eq!(h.status().contract, None);
    let reviewed = h
        .kernel
        .proposal(ProposalRequest {
            proposal: staged.pending[0].proposal.clone(),
        })
        .unwrap();
    assert!(
        reviewed
            .review
            .iter()
            .any(|line| line.contains("unauthenticated"))
    );
    assert_eq!(reviewed.proposal.replaces, Some(None));
    h.approve(&staged.pending[0].proposal);
    assert_eq!(h.record().recorded.len(), 1);
    // The historical contract approval has no authority: 422 is a mismatch again.
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(gate.event.contract.is_none());
    let report = report_object(&h, &gate.event);
    assert_eq!(
        report["contract"],
        json!({"state": "unauthenticated", "digest": historical})
    );
    assert!(report["bound"].get("contract").is_none());
    // A strict pass after recovery still becomes verified without historical authority.
    h.set_port("rejected", 500, "req-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    h.set_port("rejected", 422, "port-2");
    let again = h.propose(&contract(1, p4_rules(422))).unwrap();
    h.approve(&again);
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn forged_decisions_in_trusted_history_are_invalid_state() {
    let mut h = Harness::new();
    h.record();
    let forged = Event::Approve(Decision {
        proposal: "d-9".into(),
        proposal_digest: digest("x"),
        at: AT.into(),
    });
    h.store.lock().unwrap().commit(forged, Vec::new()).unwrap();
    assert_eq!(
        h.kernel.gate(request()).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn stale_original_revision_fails_and_lock_contention_propagates() {
    let mut h = Harness::new();
    h.record();
    h.source_revision.set(2);
    assert!(!h.gate().event.passed);
    let _held = h.store.lock().unwrap();
    assert_eq!(
        h.kernel
            .status(StatusRequest { unit: None })
            .unwrap_err()
            .code,
        ErrorCode::Locked
    );
}

fn report_object(h: &Harness, gate: &GateEvent) -> serde_json::Value {
    let address = gate.report.clone().unwrap();
    let text = h.store.0.borrow().objects[&address].clone();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn without_an_approved_contract_error_messages_are_compared() {
    // Review finding 3: an unapproved default must not relax comparison.
    let mut h = Harness::new();
    h.original
        .borrow_mut()
        .insert("pong".into(), (-1, "boom".into()));
    h.record();
    h.set_port("pong", -1, "different message");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    assert_eq!(statuses(&report, "pong"), ["mismatch"]);
    let point = report.points.iter().find(|p| p.point == "pong").unwrap();
    assert_eq!(
        point.outcomes[0].differences[0].path,
        "pong:$.result.error.message"
    );
    // Only an approved contract can turn message comparison off.
    let mut relaxed: serde_json::Value = serde_json::from_str(&contract(1, json!({}))).unwrap();
    relaxed["compare"]["messages"] = json!(false);
    let id = h.propose(&relaxed.to_string()).unwrap();
    h.approve(&id);
    assert!(h.gate().event.passed);
}

#[test]
fn status_is_not_verified_when_gate_evidence_disappears() {
    // Review finding 4.
    let mut h = Harness::new();
    h.record();
    let gate = h.gate().event;
    assert!(gate.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    let report = gate.report.clone().unwrap();
    let text = h.store.0.borrow_mut().objects.remove(&report).unwrap();
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("cannot be resolved")),
        "{:?}",
        status.reasons
    );
    h.store.0.borrow_mut().objects.insert(report, text);
    let observations = gate.observations.unwrap();
    h.store.0.borrow_mut().objects.remove(&observations);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn contract_review_refuses_noncanonical_objects_even_at_their_correct_hash() {
    let mut h = Harness::new();
    let text = format!("{}\n", contract(1, p4_rules(422)));
    let address = digest(&text);
    h.store
        .lock()
        .unwrap()
        .commit(
            Event::Propose(Proposal {
                id: "d-1".into(),
                at: AT.into(),
                unit: UNIT.into(),
                action: Action::SetContract,
                candidate: None,
                replaces: None,
                contract_digest: Some(address.clone()),
                prior_contract_digest: Some(None),
                policy_digest: None,
                prior_policy_digest: None,
                reason: "review".into(),
            }),
            vec![StagedObject {
                digest: address,
                text,
            }],
        )
        .unwrap();
    let err = h
        .kernel
        .proposal(ProposalRequest {
            proposal: "d-1".into(),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(err.message.contains("not canonical"), "{err}");
}

#[test]
fn contract_revision_review_shows_old_and_new_assertions() {
    // Review finding 5: 422 back to 500 under the same rule id must be visible.
    let mut h = Harness::new();
    h.record();
    let first = h.propose(&contract(1, p4_rules(422))).unwrap();
    h.approve(&first);
    let mut rules = p4_rules(500);
    rules["request-id"]["category"] = json!("out-of-scope");
    rules.as_object_mut().unwrap().remove("request-id");
    let second = h.propose(&contract(2, rules)).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review
        .join("\n");
    assert!(review.contains("old: must-change"), "{review}");
    assert!(
        review.contains(r#"expecting {"result":{"ok":{"$map":[["status",422]]}}}"#),
        "{review}"
    );
    assert!(
        review.contains(r#"expecting {"result":{"ok":{"$map":[["status",500]]}}}"#),
        "{review}"
    );
    assert!(review.contains("removed rule \"request-id\""), "{review}");
    assert!(review.contains("compare settings"), "{review}");
}

#[test]
fn contract_revision_review_identifies_a_removed_assertion() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose(&contract(1, p4_rules(422))).unwrap();
    h.approve(&first);
    let second = h.propose(&contract(2, json!({}))).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review;
    let removed = review
        .iter()
        .find(|line| line.starts_with(r#"removed rule "status": "#))
        .unwrap();
    assert!(
        removed.contains(&format!(
            r#"must-change rejected:$.result.ok{{"status"}} in {} expecting {{"result":{{"ok":{{"$map":[["status",422]]}}}}}}"#,
            multi_id()
        )),
        "{removed}"
    );
    assert!(removed.contains("weakened"), "{removed}");
}

#[test]
fn a_failed_prepare_reports_every_planned_point_as_not_run() {
    // Review finding 8.
    let mut h = Harness::new();
    h.record();
    h.prepare_fails.set(true);
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    assert_eq!(report.points.len(), 4);
    assert!(
        report
            .points
            .iter()
            .all(|p| p.verdict().as_str() == "not-run")
    );
    let object = report_object(&h, &gate.event);
    assert_eq!(object["kernel_checks"]["comparison"], "not-run");
    assert_eq!(object["arms"][0]["counts"]["not-run"], 4);
}

#[test]
fn root_expectations_must_assert_exactly_the_declared_components() {
    // Review finding 10.
    let mut h = Harness::new();
    h.record();
    let empty = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$"}, "expected": {}}});
    assert_eq!(
        h.propose(&contract(1, empty)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let undeclared = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$.stdout"},
        "expected": {"stdout": {"$bytes": ""}}}});
    assert_eq!(
        h.propose(&contract(1, undeclared)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let whole = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$"},
        "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}}});
    assert!(h.propose(&contract(1, whole)).is_ok());
}

fn evidence_validator() -> jsonschema::Validator {
    let schema = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "urn:ata-protocol:schema:value:0",
            schema(include_str!("../../../schemas/value.schema.json")),
        )
        .unwrap()
        .add(
            "urn:ata-protocol:schema:scenario:0",
            schema(include_str!("../../../schemas/scenario.schema.json")),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&schema(include_str!(
            "../../../schemas/evidence.schema.json"
        )))
        .unwrap()
}

#[test]
fn signed_reports_validate_against_the_evidence_schema_for_pass_and_preflight_failure() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    // Preflight failure: a discovered scope without a baseline.
    let failed = h.gate().event;
    assert!(!failed.passed && failed.plan.is_none() && failed.baseline.is_none());
    let object = report_object(&h, &failed);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator
            .iter_errors(&object)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    assert!(object.get("arm_plan").is_none());
    assert_eq!(object["contract"], json!({"state": "none"}));
    assert!(object.get("original_observations").is_none());
    h.record();
    let id = h.propose(&contract(1, p4_rules(422))).unwrap();
    h.approve(&id);
    h.set_port("rejected", 422, "port-2");
    let passed = h.gate().event;
    assert!(passed.passed);
    let object = report_object(&h, &passed);
    assert_eq!(
        object["contract"],
        json!({"state": "approved", "digest": passed.contract})
    );
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator
            .iter_errors(&object)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
}

fn ambiguous_status() -> Observation {
    Observation::from_json(&json!({
        "result": {"ok": {"$map": [
            ["status", 500],
            [{"$string": "status", "native": "char"}, 501],
            ["id", "req-2"]
        ]}}
    }))
    .unwrap()
}

fn set_ambiguous_status_port(h: &Harness) {
    *h.port.borrow_mut() = Port::Observation("rejected", ambiguous_status());
}

#[test]
fn signed_report_for_an_ambiguous_exclusion_validates_against_the_evidence_schema() {
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose(&contract(
            1,
            json!({"status": {
                "category": "out-of-scope",
                "selector": {"path": "rejected:$.result.ok{\"status\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    set_ambiguous_status_port(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(
        statuses(gate.report.as_ref().unwrap(), "rejected"),
        ["not-run", "mismatch"]
    );
    let object = report_object(&h, &gate.event);
    assert_eq!(object["arms"][0]["unapplied"], json!(["status"]));
    let validator = evidence_validator();
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    let warning = object["warnings"][0].as_str().unwrap();
    assert!(
        warning.contains(r#"rule "status":"#) && warning.contains("does not resolve uniquely"),
        "{warning}"
    );
}

#[test]
fn ambiguous_port_does_not_suppress_expectation_equal_to_baseline_warning() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose(&contract(1, p4_rules(500))).unwrap();
    h.approve(&id);
    set_ambiguous_status_port(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("equals the baseline")),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("does not resolve uniquely")),
        "{:?}",
        report.warnings
    );
}

#[test]
fn may_differ_reports_match_vs_differs_as_allowed_and_fails_on_sibling_mismatch() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose(&contract(
            1,
            json!({"request-id": {
                "category": "may-differ",
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);

    // 1. Identical port -> `may-differ` reports `match` (distinct from `differs-as-allowed`).
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts.get("differs-as-allowed"), None);
    assert_eq!(gate.event.counts["match"], 5);
    assert_eq!(
        statuses(gate.report.as_ref().unwrap(), "rejected"),
        ["match", "match"]
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );

    // 2. Allowed sub-path differs -> `differs-as-allowed`, kept distinct from `match`, gate passes.
    h.set_port("rejected", 500, "port-2");
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["differs-as-allowed"], 1);
    assert_eq!(gate.event.counts["match"], 4);
    let report = gate.report.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["differs-as-allowed", "match"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    assert_eq!(
        point.outcomes[0].differences[0].path,
        "rejected:$.result.ok{\"id\"}"
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    assert_eq!(h.status().status, UnitStatus::Verified);

    // 3. Sibling preserved field differs -> `preserve` fails with `mismatch`.
    h.set_port("rejected", 422, "port-2");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["differs-as-allowed", "mismatch"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    assert_eq!(
        point.outcomes[1].differences[0].path,
        "rejected:$.result.ok{\"status\"}"
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
}

#[test]
fn may_differ_preserves_non_vacuity_and_does_not_relax_baseline_reproduction() {
    // Non-vacuity: `may-differ` + `out-of-scope` covering all components evaluates 0 assertions.
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose(&contract(
            1,
            json!({
                "a": {"category": "out-of-scope", "selector": {"path": "created:$"}},
                "b": {"category": "may-differ", "selector": {"path": "rejected:$.result"}},
                "c": {"category": "out-of-scope", "selector": {"path": "still:$"}},
                "d": {"category": "out-of-scope", "selector": {"path": "pong:$"}},
            }),
        ))
        .unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r.contains("no behavioral assertion"))
    );
    assert_eq!(gate.report.unwrap().assertions(), 0);

    // Baseline reproduction: `may-differ` does not relax original replay.
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose(&contract(
            1,
            json!({"request-id": {
                "category": "may-differ",
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    h.original
        .borrow_mut()
        .insert("rejected".into(), (500, "req-drifted".into()));
    let gate = h.gate();
    assert!(!gate.event.passed);
    let object = report_object(&h, &gate.event);
    assert_eq!(object["kernel_checks"]["baseline_reproduction"], "fail");
}

#[test]
fn new_requirement_evaluates_baseline_free_scenarios_and_validates_schema() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();

    let extra = Scenario::from_body(json!({
        "steps": [{"action": "new_feature", "input": 7}],
        "points": {
            "added": {"after_step": 0, "components": ["result"]},
            "ignored": {"after_step": 0, "components": ["result"]}
        }
    }))
    .unwrap();
    let extra_id = extra.scenario_id.clone();

    // Multi-point `x-scenarios` without covering the second point is refused.
    let mut incomplete: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"req": {
            "category": "new-requirement",
            "selector": {"scenario": extra_id, "path": "added:$"},
            "expected": {"result": {"ok": 77}}
        }}),
    ))
    .unwrap();
    incomplete["x-scenarios"] = json!([extra.to_json()]);
    assert_eq!(
        h.propose(&incomplete.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    // Covering `added` with `new-requirement` and `ignored` with root `out-of-scope` succeeds.
    let mut doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req": {
                "category": "new-requirement",
                "selector": {"scenario": extra_id, "path": "added:$"},
                "expected": {"result": {"ok": 77}}
            },
            "ign": {
                "category": "out-of-scope",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    doc["x-scenarios"] = json!([extra.to_json()]);
    let id = h.propose(&doc.to_string()).unwrap();
    h.approve(&id);

    // 1. Port meets expectation -> `meets-requirement`, no baseline on the point.
    h.extra_port.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 77}})).unwrap(),
    );
    h.extra_port.borrow_mut().insert(
        (extra_id.clone(), "ignored".into()),
        Observation::from_json(&json!({"result": {"ok": "ignored-val"}})).unwrap(),
    );
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["match"], 4);
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["out-of-scope"], 1);
    let report = gate.report.unwrap();
    assert_eq!(report.assertions(), 5);
    let added = report.points.iter().find(|p| p.point == "added").unwrap();
    assert!(added.baseline.is_none());
    assert!(added.port.is_some());
    assert_eq!(added.outcomes[0].status.as_str(), "meets-requirement");
    assert_eq!(
        added.outcomes[0].expectation.as_ref().unwrap(),
        &json!({"result": {"ok": 77}})
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    let added_json = object["arms"][0]["points"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["point"] == "added")
        .unwrap();
    assert!(added_json.get("baseline").is_none());
    assert!(added_json.get("baseline_kind").is_none());
    assert_eq!(h.status().status, UnitStatus::Verified);

    // 2. Port fails expectation -> `mismatch` at `added:$.result.ok`.
    h.extra_port.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 88}})).unwrap(),
    );
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    let added = report.points.iter().find(|p| p.point == "added").unwrap();
    assert_eq!(added.outcomes[0].status.as_str(), "mismatch");
    assert_eq!(added.outcomes[0].differences[0].path, "added:$.result.ok");
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);

    // 3. Missing port observation for baseline-free scenario -> `missing` (incomplete).
    h.extra_port
        .borrow_mut()
        .remove(&(extra_id.clone(), "added".into()));
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.report.unwrap();
    assert_eq!(statuses(&report, "added"), ["missing"]);
    assert!(report.no_mismatch());

    // 4. Proposing `new-requirement` before `record`, then recording a baseline that includes
    // the same scenario, must fail at gate `bindings` rather than silently overriding baseline.
    let mut conflict_h = Harness::new();
    let baseline_scenario = scenarios()[0].clone();
    let mut conflict_doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req_created": {
                "category": "new-requirement",
                "selector": {"scenario": multi_id(), "path": "created:$"},
                "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}
            },
            "ign_rejected": {
                "category": "out-of-scope",
                "selector": {"scenario": multi_id(), "path": "rejected:$"}
            },
            "ign_still": {
                "category": "out-of-scope",
                "selector": {"scenario": multi_id(), "path": "still:$"}
            }
        }),
    ))
    .unwrap();
    conflict_doc["x-scenarios"] = json!([baseline_scenario.to_json()]);
    let pid = conflict_h.propose(&conflict_doc.to_string()).unwrap();
    conflict_h.approve(&pid);
    conflict_h.record();
    let gate = conflict_h.gate();
    assert!(!gate.event.passed);
    let obj = report_object(&conflict_h, &gate.event);
    assert_eq!(obj["kernel_checks"]["bindings"], "fail");
}

#[test]
fn ambiguous_may_differ_grants_nothing_and_fails_on_difference() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose(&contract(
            1,
            json!({"status": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.ok{\"status\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    set_ambiguous_status_port(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(
        statuses(gate.report.as_ref().unwrap(), "rejected"),
        ["not-run", "mismatch"]
    );
    let object = report_object(&h, &gate.event);
    assert_eq!(object["arms"][0]["unapplied"], json!(["status"]));
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
}

#[test]
fn contract_schema_agrees_with_may_differ_and_new_requirement_rules() {
    let schema_json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "urn:ata-protocol:schema:value:0",
            schema_json(include_str!("../../../schemas/value.schema.json")),
        )
        .unwrap()
        .add(
            "urn:ata-protocol:schema:scenario:0",
            schema_json(include_str!("../../../schemas/scenario.schema.json")),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let schema = jsonschema::options()
        .with_registry(&registry)
        .build(&schema_json(include_str!(
            "../../../schemas/contract.schema.json"
        )))
        .unwrap();

    let sid = multi_id();
    let valid_cases = [
        contract(
            1,
            json!({"md": {"category": "may-differ", "selector": {"path": "rejected:$.result.ok{\"id\"}"}}}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"scenario": sid, "path": "added:$"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
    ];
    for text in valid_cases {
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(schema.is_valid(&value), "{text}");
        assert!(
            ata_types::contract::Contract::parse(&text).is_ok(),
            "{text}"
        );
    }

    let invalid_cases = [
        contract(
            1,
            json!({"md": {"category": "may-differ", "selector": {"path": "rejected:$"}}}),
        ),
        contract(
            1,
            json!({"md": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.ok"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"path": "added:$"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"scenario": sid, "path": "added:$.result"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"scenario": sid, "path": "added:$"}
            }}),
        ),
    ];
    for text in invalid_cases {
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(!schema.is_valid(&value), "schema accepted {text}");
        assert!(
            ata_types::contract::Contract::parse(&text).is_err(),
            "reader accepted {text}"
        );
    }
}

#[test]
fn zero_baseline_unit_transitions_from_discovered_to_verified_via_new_requirement() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    // Never call h.record(): the unit starts in `Discovered` with zero baseline.
    assert_eq!(h.status().status, UnitStatus::Discovered);

    let extra = Scenario::from_body(json!({
        "steps": [{"action": "zero-baseline-op"}],
        "points": {
            "added": {"after_step": 0, "components": ["result"]},
            "ignored": {"after_step": 0, "components": ["result"]}
        }
    }))
    .unwrap();
    let extra_id = extra.scenario_id.clone();

    let mut doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req": {
                "category": "new-requirement",
                "selector": {"scenario": extra_id, "path": "added:$"},
                "expected": {"result": {"ok": 77}}
            },
            "ign": {
                "category": "out-of-scope",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    doc["x-scenarios"] = json!([extra.to_json()]);
    let id = h.propose(&doc.to_string()).unwrap();
    h.approve(&id);

    // 1. Before passing the gate, verify and agent_snapshot evaluate the baseline-free contract.
    h.extra_port.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 88}})).unwrap(),
    );
    h.extra_port.borrow_mut().insert(
        (extra_id.clone(), "ignored".into()),
        Observation::from_json(&json!({"result": {"ok": "ignored-val"}})).unwrap(),
    );
    let verify = h.kernel.verify(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(verify.baseline.is_none());
    assert!(verify.contract.is_some());
    assert!(!verify.report.no_mismatch());
    let snap = h
        .kernel
        .agent_snapshot(UnitRequest { unit: UNIT.into() })
        .unwrap();
    assert_eq!(snap.state.status, UnitStatus::Discovered);
    assert!(snap.comparison.is_some());

    // 2. Port meets requirement -> gate passes and unit transitions Discovered -> Verified.
    h.extra_port.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 77}})).unwrap(),
    );
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert!(gate.event.baseline.is_none());
    assert!(gate.event.source_revision.is_none());
    assert!(gate.event.contract.is_some());
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["out-of-scope"], 1);
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    assert_eq!(
        object["kernel_checks"]["baseline_reproduction"],
        "not-applicable"
    );
    assert!(object.get("original_observations").is_none());
    assert!(object["bound"].get("baseline-set").is_none());
    assert_eq!(h.status().status, UnitStatus::Verified);

    // 3. Changing target revision invalidates Verified back to Discovered.
    h.target_revision.set(2);
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("target revision changed since gate"))
    );

    // 4. Out-of-scope alone on a zero-baseline scenario is refused at proposal time.
    let mut vacuous_h = Harness::new();
    let mut vacuous_doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "ign_added": {
                "category": "out-of-scope",
                "selector": {"scenario": extra_id, "path": "added:$"}
            },
            "ign_ignored": {
                "category": "out-of-scope",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    vacuous_doc["x-scenarios"] = json!([extra.to_json()]);
    assert_eq!(
        vacuous_h
            .propose(&vacuous_doc.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // 5. After history recovery, baseline-free verification is refused (missing baseline is not absent).
    h.store.0.borrow_mut().log.pop();
    h.kernel.recover().unwrap();
    h.kernel.discover().unwrap();
    let id2 = h.propose(&doc.to_string()).unwrap();
    h.approve(&id2);
    let post_recovery_gate = h.gate();
    assert!(!post_recovery_gate.event.passed);
    assert!(
        post_recovery_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("recovery"))
    );
    assert_eq!(h.status().status, UnitStatus::Discovered);
}

#[test]
fn agent_kernel_api_enforces_review_guards_and_sanitizes_errors_while_refusing_decisions() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline;
    let id = h.propose(&contract(1, json!({}))).unwrap();

    // Even a Kernel constructed directly for the agent channel refuses user-only decide/recover.
    let mut agent = Kernel::new_agent(
        Box::new(Source {
            revision: h.source_revision.clone(),
            values: h.original.clone(),
            rejected: h.original_rejected.clone(),
            received: h.original_received.clone(),
            scenario_change: h.scenario_change.clone(),
        }),
        Box::new(Target {
            prepare_fails: h.prepare_fails.clone(),
            revision: h.target_revision.clone(),
            values: h.ported.clone(),
            extra_port: h.extra_port.clone(),
            port: h.port.clone(),
            check: None,
        }),
        Box::new(BuiltinComparator),
        Box::new(h.store.clone()),
        Box::new(|| AT.to_owned()),
    );

    let reviewed = agent
        .proposal(ProposalRequest {
            proposal: id.clone(),
        })
        .unwrap();
    assert_eq!(
        agent
            .decide(DecideRequest {
                proposal: id.clone(),
                proposal_digest: reviewed.proposal_digest,
                approve: true,
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(agent.recover().unwrap_err().code, ErrorCode::InvalidRequest);

    // During pending review, AgentKernelApi work methods enforce ReviewRequired.
    assert_eq!(
        agent.agent_discover().unwrap_err().code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent
            .agent_record(RecordRequest { units: None })
            .unwrap_err()
            .code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent.agent_scaffold(request()).unwrap_err().code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent.agent_gate(request()).unwrap_err().code,
        ErrorCode::ReviewRequired
    );

    // AgentKernelApi::agent_propose and agent_status remain available in review without leaking digests.
    let summary = agent
        .agent_propose(ProposeRequest {
            unit: UNIT.into(),
            contract: contract(1, json!({})),
            reason: "agent proposal in review".into(),
        })
        .unwrap();
    assert_eq!(summary.action, Action::SetContract);
    let statuses = agent.agent_status(StatusRequest { unit: None }).unwrap();
    assert!(statuses[0].review);

    // Approve via the user channel, then verify sanitized errors and redacted gate responses.
    h.approve(&id);
    h.prepare_fails.set(true);
    let err = agent.agent_verify(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::RoleFailure);
    assert!(!err.message.contains("build failed"));
    assert!(!agent.agent_gate(request()).unwrap().passed);

    h.prepare_fails.set(false);
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = agent.agent_verify(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));

    h.store.0.borrow_mut().locked = true;
    let err = agent.agent_gate(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::Locked);
    assert!(!err.message.contains("held"));
    h.store.0.borrow_mut().locked = false;
}

fn policy_doc(version: u64, held_out: u64, checks: serde_json::Value) -> String {
    json!({
        "schema": "urn:ata-protocol:schema:policy:0",
        "scope": UNIT,
        "version": version,
        "held_out": held_out,
        "checks": checks,
    })
    .to_string()
}

#[test]
fn gate_policy_approval_lifecycle_review_and_invalidation() {
    let mut h = Harness::new();
    h.record();
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    assert_eq!(h.status().policy, None);

    // Wrong scope and invalid JSON are rejected.
    let bad_scope = json!({
        "schema": "urn:ata-protocol:schema:policy:0",
        "scope": "other-unit",
        "version": 1
    })
    .to_string();
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: bad_scope,
                reason: "wrong scope".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy:
                    r#"{"schema":"urn:ata-protocol:schema:policy:0","scope":"drafts","version":0}"#
                        .into(),
                reason: "bad version".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Propose initial policy v1 with held_out = 2 and two checks.
    let v1 = policy_doc(
        1,
        2,
        json!({
            "diff": {
                "kind": "differential",
                "verifier": "ext-diff",
                "scenarios": "selection",
                "bound": ["policy", "baseline-set"]
            },
            "audit": {
                "kind": "x-audit",
                "verifier": "auditor",
                "scenarios": [multi_id()],
                "bound": ["policy"]
            }
        }),
    );
    let p1 = h
        .kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: v1,
            reason: "adopt initial gate policy".into(),
        })
        .unwrap()
        .proposal;
    assert_eq!(p1.action, Action::SetPolicy);
    let p1_digest = p1.policy_digest.clone().unwrap();
    assert_eq!(p1.prior_policy_digest, Some(None));

    // Pending policy proposal does not activate policy yet, but marks agent review.
    assert_eq!(h.status().policy, None);
    assert!(h.agent_status().review);

    // Review shows initial adoption details and full canonical document.
    let review1 = h
        .kernel
        .proposal(ProposalRequest {
            proposal: p1.id.clone(),
        })
        .unwrap();
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.contains("old policy: none (initial adoption)"))
    );
    assert!(review1.review.iter().any(|l| l.contains(&p1_digest)));
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.contains("held_out: 0 -> 2"))
    );
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.starts_with("added check \"diff\":"))
    );
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.starts_with("full document: "))
    );

    // Sibling v1 proposal becomes stale once p1 is approved.
    let sibling = h
        .kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc(1, 1, json!({})),
            reason: "competing".into(),
        })
        .unwrap()
        .proposal;
    h.approve(&p1.id);
    let sibling_review = h
        .kernel
        .proposal(ProposalRequest {
            proposal: sibling.id.clone(),
        })
        .unwrap();
    assert_eq!(
        h.kernel
            .decide(DecideRequest {
                proposal: sibling.id,
                proposal_digest: sibling_review.proposal_digest,
                approve: true,
            })
            .unwrap_err()
            .code,
        ErrorCode::ProposalChanged
    );

    // Activating policy sets status().policy and invalidates the prior passing gate.
    let st = h.status();
    assert_eq!(st.policy.as_deref(), Some(p1_digest.as_str()));
    assert_eq!(st.status, UnitStatus::Recorded);
    assert!(
        st.reasons.iter().any(|r| r == "policy changed since gate"),
        "{:?}",
        st.reasons
    );

    // Monotonic version enforcement: v1 or v3 rejected while v1 is active.
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy_doc(1, 2, json!({})),
                reason: "repeat version".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy_doc(3, 2, json!({})),
                reason: "skipped version".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Revision v2 weakens held_out, drops a bound key, narrows scenarios, and removes a check.
    let v2 = policy_doc(
        2,
        1,
        json!({
            "diff": {
                "kind": "differential",
                "verifier": "ext-diff",
                "scenarios": [multi_id()],
                "bound": ["policy"]
            }
        }),
    );
    let p2 = h
        .kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: v2,
            reason: "relax policy".into(),
        })
        .unwrap()
        .proposal;
    assert_eq!(p2.prior_policy_digest, Some(Some(p1_digest.clone())));
    let review2 = h
        .kernel
        .proposal(ProposalRequest {
            proposal: p2.id.clone(),
        })
        .unwrap();
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: held-out count reduced")),
        "{:?}",
        review2.review
    );
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: check \"diff\" dropped bound key \"baseline-set\"")),
        "{:?}",
        review2.review
    );
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: check \"diff\" narrowed scenarios")),
        "{:?}",
        review2.review
    );
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: required check \"audit\" removed")),
        "{:?}",
        review2.review
    );
    assert!(
        !review2
            .review
            .iter()
            .any(|l| l.starts_with("full document: "))
    );

    // Losing key makes the historical policy unauthenticated in status.
    h.store.0.borrow_mut().key_unavailable = true;
    let untrusted = h.status();
    assert_eq!(untrusted.policy, None);
    assert!(
        untrusted
            .reasons
            .iter()
            .any(|r| r.contains(&format!("historical policy {p1_digest} is unauthenticated"))),
        "{:?}",
        untrusted.reasons
    );
}
