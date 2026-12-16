//! Kernel trust and comparison contracts over isolated in-memory sides and state.
//!
//! The sides are deliberately shape-free: the scenarios' steps are opaque action names and
//! the kernel sees only `(scenario_id, point)` keys, components and observation values.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ata_compare::BuiltinComparator;
use ata_kernel::Kernel;
use ata_types::api::*;
use ata_types::compare::{ComparisonInForce, ComparisonSource};
use ata_types::contract::CompareSettings;
use ata_types::json::{canonical_json, digest, serde_json::json};
use ata_types::scenario::{ExecutionReply, Failure, Observation, PointObservation, Scenario};
use ata_types::sides::{
    CheckerRequest, ComponentIdentity, EvidenceItem, EvidenceStatus, OriginalSide, Recording,
    SideError, SideIdentity, TargetSide,
};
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

    fn initialize(&mut self, config: SessionConfig) -> Result<Session, ApiError> {
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            project_id: "1".repeat(32),
            tool: config.tool,
            manifest: config.manifest,
            source: config.source,
            target: config.target,
            workspace: config.workspace,
            snapshot: Some(config.snapshot),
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

    fn object_bytes(&self, hash: String) -> Result<Option<Vec<u8>>, ApiError> {
        Ok(self.object(hash)?.map(String::into_bytes))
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
            assert_eq!(object.digest, digest(&object.bytes));
            let text = String::from_utf8(object.bytes).expect("test objects are UTF-8");
            data.objects.entry(object.digest).or_insert(text);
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

struct FakeOriginal {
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

impl OriginalSide for FakeOriginal {
    fn identity_for(&self, source: &str) -> SideIdentity {
        SideIdentity {
            tool: "test".into(),
            version: "1".into(),
            name: source.to_owned(),
            observations: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<ata_types::sides::DiscoveredUnit>, SideError> {
        Ok(vec![ata_types::sides::DiscoveredUnit {
            id: UNIT.into(),
            source: "original".into(),
        }])
    }

    fn revision(&mut self, unit: String, _source: String) -> Result<String, SideError> {
        assert_eq!(unit, UNIT);
        Ok(self.revision.get().to_string())
    }

    fn record(
        &mut self,
        units: Vec<ata_types::sides::DiscoveredUnit>,
    ) -> Result<Vec<Recording>, SideError> {
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].id, UNIT);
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
            source: units[0].source.clone(),
            revision: self.revision.get().to_string(),
            scenarios,
            reply,
        }])
    }
}

#[derive(Default, Clone)]
enum TargetReply {
    #[default]
    Values,
    Drop(&'static str),
    Duplicate,
    Observation(&'static str, Observation),
    WireRecord(PointObservation),
    Fail,
    Crash,
}

type CheckResponder = Box<dyn FnMut(&CheckerRequest) -> Result<EvidenceItem, SideError>>;

struct Target {
    prepare_fails: Rc<Cell<bool>>,
    prepare_calls: Rc<Cell<usize>>,
    revision: Rc<Cell<u8>>,
    values: Rc<RefCell<Values>>,
    extra_target: Rc<RefCell<BTreeMap<(String, String), Observation>>>,
    target_reply: Rc<RefCell<TargetReply>>,
    run_calls: Rc<RefCell<Vec<Vec<String>>>>,
    checkers: Rc<RefCell<Vec<ComponentIdentity>>>,
    checkers_error: Rc<RefCell<Option<String>>>,
    check_requests: Rc<RefCell<Vec<CheckerRequest>>>,
    run_check: Rc<RefCell<Option<CheckResponder>>>,
    default_compare: Rc<Cell<Option<CompareSettings>>>,
}

impl TargetSide for Target {
    fn identity(&self) -> SideIdentity {
        SideIdentity {
            tool: "test".into(),
            version: "1".into(),
            name: "target".into(),
            observations: vec!["result".into()],
        }
    }
    fn files(&mut self, _unit: String) -> Result<Vec<String>, SideError> {
        Ok(Vec::new())
    }
    fn revision(&mut self, _unit: String) -> Result<String, SideError> {
        Ok(self.revision.get().to_string())
    }
    fn prepare(&mut self, _unit: String) -> Result<String, SideError> {
        self.prepare_calls.set(self.prepare_calls.get() + 1);
        if self.prepare_fails.get() {
            return Err(SideError {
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
    ) -> Result<ExecutionReply, SideError> {
        self.run_calls.borrow_mut().push(
            scenarios
                .iter()
                .map(|scenario| scenario.scenario_id.clone())
                .collect(),
        );
        let extra = self.extra_target.borrow();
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
        let mut out = match &*self.target_reply.borrow() {
            TargetReply::Values => reply(&values, None),
            TargetReply::Drop(point) => reply(&values, Some(point)),
            TargetReply::Duplicate => {
                let mut reply = reply(&values, None);
                reply.observations.push(reply.observations[0].clone());
                reply
            }
            TargetReply::Observation(point, observation) => {
                let mut reply = reply(&values, None);
                reply
                    .observations
                    .iter_mut()
                    .find(|record| record.point == *point)
                    .unwrap()
                    .observation = observation.clone();
                reply
            }
            TargetReply::WireRecord(record) => {
                let mut reply = reply(&values, None);
                reply.observations.retain(|item| item.point != record.point);
                reply.observations.push(record.clone());
                reply
            }
            TargetReply::Fail => {
                let mut reply = reply(&values, None);
                reply.observations.retain(|o| o.scenario_id != multi_id());
                reply.failures.push(Failure {
                    scenario_id: multi_id(),
                    reason: "connection dropped".into(),
                });
                reply
            }
            TargetReply::Crash => {
                return Err(SideError {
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
    fn checkers(&self) -> Result<Vec<ComponentIdentity>, SideError> {
        if let Some(message) = self.checkers_error.borrow().as_ref() {
            return Err(SideError {
                message: message.clone(),
            });
        }
        Ok(self.checkers.borrow().clone())
    }
    fn default_compare(&self, _source: &str) -> Option<CompareSettings> {
        self.default_compare.get()
    }
    fn run_check(
        &mut self,
        _unit: String,
        _revision: String,
        request: CheckerRequest,
    ) -> Result<EvidenceItem, SideError> {
        self.check_requests.borrow_mut().push(request.clone());
        if let Some(handler) = self.run_check.borrow_mut().as_mut() {
            return handler(&request);
        }
        Err(SideError {
            message: "no check handler installed".into(),
        })
    }
}

struct Harness {
    kernel: Kernel,
    store: MemoryStore,
    original: Rc<RefCell<Values>>,
    original_rejected: Rc<RefCell<Option<Observation>>>,
    target_values: Rc<RefCell<Values>>,
    extra_target: Rc<RefCell<BTreeMap<(String, String), Observation>>>,
    target_reply: Rc<RefCell<TargetReply>>,
    original_revision: Rc<Cell<u8>>,
    target_revision: Rc<Cell<u8>>,
    prepare_fails: Rc<Cell<bool>>,
    prepare_calls: Rc<Cell<usize>>,
    run_calls: Rc<RefCell<Vec<Vec<String>>>>,
    checkers: Rc<RefCell<Vec<ComponentIdentity>>>,
    checkers_error: Rc<RefCell<Option<String>>>,
    check_requests: Rc<RefCell<Vec<CheckerRequest>>>,
    run_check: Rc<RefCell<Option<CheckResponder>>>,
    original_received: Rc<RefCell<Option<PointObservation>>>,
    scenario_change: Rc<Cell<ScenarioChange>>,
    default_compare: Rc<Cell<Option<CompareSettings>>>,
}

impl Harness {
    fn new() -> Self {
        let store = MemoryStore::default();
        let original = Rc::new(RefCell::new(original_values()));
        let original_rejected = Rc::new(RefCell::new(None));
        let target_values = Rc::new(RefCell::new(original_values()));
        let extra_target = Rc::new(RefCell::new(BTreeMap::new()));
        let target_reply = Rc::new(RefCell::new(TargetReply::Values));
        let original_revision = Rc::new(Cell::new(1));
        let target_revision = Rc::new(Cell::new(1));
        let prepare_fails = Rc::new(Cell::new(false));
        let prepare_calls = Rc::new(Cell::new(0));
        let run_calls = Rc::new(RefCell::new(Vec::new()));
        let checkers = Rc::new(RefCell::new(Vec::new()));
        let checkers_error = Rc::new(RefCell::new(None));
        let check_requests = Rc::new(RefCell::new(Vec::new()));
        let run_check = Rc::new(RefCell::new(None));
        let original_received = Rc::new(RefCell::new(None));
        let scenario_change = Rc::new(Cell::new(ScenarioChange::default()));
        let default_compare = Rc::new(Cell::new(None));
        let kernel = Kernel::new(
            Box::new(FakeOriginal {
                revision: original_revision.clone(),
                values: original.clone(),
                rejected: original_rejected.clone(),
                received: original_received.clone(),
                scenario_change: scenario_change.clone(),
            }),
            Box::new(Target {
                prepare_fails: prepare_fails.clone(),
                prepare_calls: prepare_calls.clone(),
                revision: target_revision.clone(),
                values: target_values.clone(),
                extra_target: extra_target.clone(),
                target_reply: target_reply.clone(),
                run_calls: run_calls.clone(),
                checkers: checkers.clone(),
                checkers_error: checkers_error.clone(),
                check_requests: check_requests.clone(),
                run_check: run_check.clone(),
                default_compare: default_compare.clone(),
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
            target_values,
            extra_target,
            target_reply,
            original_revision,
            target_revision,
            prepare_fails,
            prepare_calls,
            run_calls,
            checkers,
            checkers_error,
            check_requests,
            run_check,
            original_received,
            scenario_change,
            default_compare,
        };
        harness
            .kernel
            .init(InitRequest {
                tool: Some("test".into()),
                manifest: None,
                source: None,
                target: "target".into(),
                workspace: "migrated".into(),
                snapshot: false,
                initial_snapshot: None,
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

    fn propose_contract(&mut self, contract: &str) -> Result<String, ApiError> {
        self.kernel
            .propose_contract(ProposeContractRequest {
                unit: UNIT.into(),
                contract: contract.into(),
                reason: "test".into(),
            })
            .map(|response| response.proposal.id)
    }

    fn propose_policy(&mut self, policy: &str) -> Result<String, ApiError> {
        self.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy.into(),
                reason: "test policy".into(),
            })
            .map(|response| response.proposal.id)
    }

    fn private_bundle(&self, gate: &GateEvent) -> serde_json::Value {
        let report_digest = gate.report_digest.as_deref().unwrap();
        let key = format!("gate-{}", &report_digest[7..]);
        let raw = self.store.0.borrow().private.get(&key).unwrap().clone();
        serde_json::from_str(&raw).unwrap()
    }

    fn set_target(&mut self, point: &str, status: i64, id: &str) {
        self.target_values
            .borrow_mut()
            .insert(point.into(), (status, id.into()));
    }
}

fn request() -> UnitRequest {
    UnitRequest { unit: UNIT.into() }
}

fn contract(revision: u64, rules: serde_json::Value) -> String {
    json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": revision,
        "compare": {"key_order": true, "messages": false},
        "rules": rules,
    })
    .to_string()
}

fn status_rules(expected_status: i64) -> serde_json::Value {
    json!({
        "status": {
            "category": "must-change",
            "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"status\"}"},
            "expected": {"result": {"ok": {"$map": [["status", expected_status]]}}}
        },
        "request-id": {
            "category": "excluded",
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

    let rejected = h.propose_contract(&contract(1, status_rules(421))).unwrap();
    assert!(h.agent_status().review);
    h.decide(&rejected, false);
    assert!(!h.agent_status().review);

    let accepted = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.propose_contract(&contract(1, status_rules(423))).unwrap();
    h.approve(&accepted);
    assert!(!h.agent_status().review, "sibling contract is stale");

    let replacement = h.record().pending.remove(0);
    h.original_revision.set(2);
    h.record();
    assert!(h.agent_status().review);
    h.approve(&replacement.proposal);
    assert!(h.agent_status().review, "other replacement still pending");
    h.record();
    assert!(!h.agent_status().review, "other replacement is stale");

    h.propose_contract(&contract(2, status_rules(424))).unwrap();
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
    h.original_revision.set(2);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.last_gate, Some(true), "not a freshness claim");
    let gate = h.gate().event;
    assert_eq!(gate.reasons, ["stale original revision"]);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.last_gate, Some(false));
    assert_eq!(status.reasons, ["stale original revision"]);
    assert!(status.requires_human);
    assert_eq!(status.next_command, Some(format!("ata record {UNIT}")));
    let payload = format!("{status:?}");
    assert!(!payload.contains(&gate.report_digest.unwrap()));

    h.store.0.borrow_mut().key_unavailable = true;
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert_eq!(status.last_gate, None);
    assert!(status.requires_human);
    assert_eq!(status.next_command.as_deref(), Some("ata recover"));
}

#[test]
fn agent_projection_keeps_visible_differences_without_raw_comparison_diagnostics() {
    let mut h = Harness::new();
    h.record();
    let approved = h.propose_contract(&contract(1, status_rules(500))).unwrap();
    h.approve(&approved);
    h.set_target("rejected", 422, "target-2");
    let user = h.kernel.compare(request()).unwrap();
    assert!(!user.comparison.warnings.is_empty());
    let agent = h.kernel.agent_compare(request()).unwrap();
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
    assert!(!text.contains(user.baseline_digest.as_deref().unwrap()));
    assert!(!text.contains(user.contract_digest.as_deref().unwrap()));

    *h.target_reply.borrow_mut() = TargetReply::Fail;
    assert_eq!(
        h.kernel.compare(request()).unwrap().comparison.failures[0].1,
        "connection dropped"
    );
    let agent = h.kernel.agent_compare(request()).unwrap();
    assert_eq!(
        statuses(&agent, "rejected"),
        ["missing", "missing", "missing"]
    );
    assert!(agent.failures.is_empty());

    let unknown_scenario = digest("not a planned scenario");
    *h.target_reply.borrow_mut() = TargetReply::WireRecord(PointObservation::new(
        unknown_scenario.clone(),
        "rejected".into(),
        observation(422, "target-2"),
    ));
    let agent = h.kernel.agent_compare(request()).unwrap();
    assert_eq!(
        agent.unexpected[0].kind,
        ata_types::compare::UnexpectedKind::Extra
    );
    assert!(!agent.complete());
    assert!(!agent.to_json().to_string().contains(&unknown_scenario));
}

#[test]
fn agent_projection_preserves_error_codes_without_disclosing_side_or_object_details() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline_digest;
    for (prepare_fails, diagnostic) in [(true, "build failed"), (false, "driver crashed")] {
        h.prepare_fails.set(prepare_fails);
        *h.target_reply.borrow_mut() = TargetReply::Crash;
        assert!(
            h.kernel
                .compare(request())
                .unwrap_err()
                .message
                .contains(diagnostic)
        );
        let err = h.kernel.agent_compare(request()).unwrap_err();
        assert_eq!(err.code, ErrorCode::SideFailure);
        assert!(!err.message.contains(diagnostic));
    }
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = h.kernel.agent_compare(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));
}

#[test]
fn one_and_multi_point_scenarios_share_the_gate_and_status_path() {
    let mut h = Harness::new();
    assert_eq!(h.record().recorded.len(), 1);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.comparison.unwrap();
    assert_eq!(report.points.len(), 4);
    assert_eq!(report.assertions(), 4);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn must_change_meets_the_expectation_and_the_excluded_field_is_not_verified() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    // A proposal alone has no authority: the 422 target still fails.
    h.set_target("rejected", 422, "target-2");
    assert!(!h.gate().event.passed);
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.comparison.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["excluded", "meets-new-expectation", "match"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    // Baseline, expectation and target stay separate evidence sources.
    assert_eq!(
        point.baseline.as_ref().unwrap().to_json()["result"]["ok"]["$map"][0][1],
        500
    );
    assert_eq!(
        point.target.as_ref().unwrap().to_json()["result"]["ok"]["$map"][0][1],
        422
    );
    assert_eq!(
        point.outcomes[1].expectation.as_ref().unwrap()["result"]["ok"]["$map"][0][1],
        422
    );
    assert!(report.warnings.is_empty());
    assert_eq!(h.status().status, UnitStatus::Verified);
    // A target that still returns 500 is rejected at the selected path.
    h.set_target("rejected", 500, "target-2");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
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
    let id = h.propose_contract(&contract(1, status_rules(500))).unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed);
    assert_eq!(gate.comparison.unwrap().warnings.len(), 1);
}

#[test]
fn a_gate_with_only_exclusions_cannot_pass() {
    let mut h = Harness::new();
    h.record();
    let rules = json!({
        "a": {"category": "excluded", "selector": {"path": "created:$"}},
        "b": {"category": "excluded", "selector": {"path": "rejected:$"}},
        "c": {"category": "excluded", "selector": {"path": "still:$"}},
        "d": {"category": "excluded", "selector": {"path": "pong:$.result"}},
    });
    let id = h.propose_contract(&contract(1, rules)).unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r.contains("no behavioral assertion"))
    );
    assert_eq!(gate.comparison.unwrap().assertions(), 0);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn invalid_category_rules_and_excluded_selectors_are_refused_at_proposal() {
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
        let err = h.propose_contract(&contract(1, bad.clone())).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{bad}");
    }

    // `new_requirement_scenarios` cannot duplicate, overlap baselines, or lack a `new-requirement` rule.
    let mut dup: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"},
            "expected": {"result": {"ok": 42}}
        }}),
    ))
    .unwrap();
    dup["new_requirement_scenarios"] = json!([baseline_free.to_json(), baseline_free.to_json()]);
    assert_eq!(
        h.propose_contract(&dup.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    let mut unused: serde_json::Value = serde_json::from_str(&contract(1, json!({}))).unwrap();
    unused["new_requirement_scenarios"] = json!([baseline_free.to_json()]);
    assert_eq!(
        h.propose_contract(&unused.to_string()).unwrap_err().code,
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
    overlaps_baseline["new_requirement_scenarios"] = json!([scenarios()[0].to_json()]);
    assert_eq!(
        h.propose_contract(&overlaps_baseline.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let unknown = json!({"r": {"category": "excluded", "selector": {"scenario": multi_id(), "path": "nowhere:$"}}});
    assert_eq!(
        h.propose_contract(&contract(1, unknown)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let overlapping = json!({
        "a": {"category": "excluded", "selector": {"path": "created:$.result"}},
        "b": {"category": "excluded", "selector": {"path": "created:$.result.ok"}},
    });
    assert_eq!(
        h.propose_contract(&contract(1, overlapping))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[test]
fn contract_approval_binds_the_current_prior_and_revisions_invalidate_verdicts() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    let rival = h.propose_contract(&contract(1, json!({}))).unwrap();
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
    h.set_target("rejected", 422, "target-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    // Version must increment by one; a metadata-only revision still invalidates the gate.
    assert!(h.propose_contract(&contract(3, status_rules(422))).is_err());
    let mut revised: serde_json::Value =
        serde_json::from_str(&contract(2, status_rules(422))).unwrap();
    revised["x-note"] = json!("metadata only");
    let second = h.propose_contract(&revised.to_string()).unwrap();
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
    for (target_reply, expected) in [
        (TargetReply::Drop("still"), vec!["missing"]),
        (TargetReply::Fail, vec!["missing"]),
        (TargetReply::Crash, vec!["not-run"]),
    ] {
        *h.target_reply.borrow_mut() = target_reply;
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report = gate.comparison.unwrap();
        assert_eq!(statuses(&report, "still"), expected);
        assert!(report.no_mismatch());
    }
    // The only point of a scenario silently omitted from a valid reply is missing.
    *h.target_reply.borrow_mut() = TargetReply::Drop("pong");
    let omitted = h.gate();
    assert!(!omitted.event.passed);
    let omitted = omitted.comparison.unwrap();
    assert_eq!(statuses(&omitted, "pong"), ["missing"]);
    assert_eq!(statuses(&omitted, "rejected"), ["match"]);
    assert!(omitted.no_mismatch());
    *h.target_reply.borrow_mut() = TargetReply::Duplicate;
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(gate.comparison.unwrap().unexpected.len(), 1);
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
    let address = report["original_observations_digest"].as_str().unwrap();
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
    let mut target_reply = received.clone();
    target_reply["x-record"]["producer"] = json!("target-driver");
    *h.target_reply.borrow_mut() =
        TargetReply::WireRecord(PointObservation::from_json(&target_reply, true).unwrap());
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = report_object(&h, &gate.event);
    let original_address = report["original_observations_digest"].as_str().unwrap();
    let target_address = report["target_observations_digest"].as_str().unwrap();
    let store = h.store.0.borrow();
    for (address, mut expected) in [(original_address, received), (target_address, target_reply)] {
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
        (Some("excluded"), true),
    ] {
        let mut h = Harness::new();
        let baseline = h.record().recorded[0].baseline_digest.clone();
        if let Some(category) = category {
            let mut rule = json!({
                "category": category,
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            });
            if category == "must-change" {
                rule["expected"] = json!({"result": {"ok": {"$map": [["id", "target-2"]]}}});
            }
            let rules = json!({"request-id": rule});
            let id = h.propose_contract(&contract(1, rules)).unwrap();
            h.approve(&id);
            h.set_target("rejected", 500, "target-2");
            let initial = h.gate();
            assert!(initial.event.passed);
            assert_eq!(
                statuses(&initial.comparison.unwrap(), "rejected")[0],
                if category == "must-change" {
                    "meets-new-expectation"
                } else {
                    "excluded"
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
        assert_eq!(
            gate.event.baseline_digest.as_deref(),
            Some(baseline.as_str())
        );
        let replay_address = signed["original_observations_digest"].as_str().unwrap();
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
            assert!(gate.event.observations_digest.is_none());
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
            .propose_contract(&contract(
                1,
                json!({"status": {
                    "category": "excluded",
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
        assert!(gate.event.observations_digest.is_none());
    }
}

#[test]
fn an_unreadable_approved_contract_is_a_state_failure_not_the_default() {
    for corrupt in [false, true] {
        let mut h = Harness::new();
        h.record();
        let id = h.propose_contract(&contract(1, json!({}))).unwrap();
        h.approve(&id);
        let address = h.status().contract_digest.unwrap();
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
            h.kernel.compare(request()).unwrap_err().code,
            ErrorCode::InvalidStateFile
        );
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(gate.event.contract_digest.is_none());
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
        .propose_contract(&contract(
            1,
            json!({"unused": {
                "category": "excluded",
                "selector": {"path": "rejected:$.result.ok{\"absent\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed);
    let report = report_object(&h, &gate.event);
    assert_eq!(report["arms"][0]["unapplied"], json!(["unused"]));
    assert_eq!(statuses(&gate.comparison.unwrap(), "rejected"), ["match"]);
}

#[test]
fn replacing_a_baseline_requires_approval_even_for_identical_content() {
    let mut h = Harness::new();
    let first = h.record().recorded[0].baseline_digest.clone();
    let staged = h.record();
    assert!(staged.recorded.is_empty());
    assert_eq!(staged.pending[0].candidate_digest, first);
    // Recording again reuses the pending proposal instead of minting another.
    assert_eq!(h.record().pending[0].proposal, staged.pending[0].proposal);
    assert!(h.gate().event.passed);
    h.approve(&staged.pending[0].proposal);
    let published = h.record();
    assert_eq!(published.recorded[0].baseline_digest, first);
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
fn unauthenticated_history_refuses_writes_and_recovery_needs_baseline_approval() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&id);
    h.set_target("rejected", 422, "target-2");
    let gate = h.gate();
    assert!(gate.event.passed);
    let historical = gate.event.contract_digest.unwrap();
    // Roll back the last line (the passing gate) while the external pin stays.
    h.store.0.borrow_mut().log.pop();
    for err in [
        h.kernel.discover().unwrap_err(),
        h.kernel.record(RecordRequest { units: None }).unwrap_err(),
        h.kernel.gate(request()).unwrap_err(),
        h.propose_contract(&contract(1, json!({}))).unwrap_err(),
        h.kernel.baseline(request()).unwrap_err(),
    ] {
        assert_eq!(err.code, ErrorCode::UnauthenticatedHistory);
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
    // Recovery neither keeps the unit list, nor elects a baseline, nor activates a contract.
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
    assert_eq!(h.status().contract_digest, None);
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
    assert!(gate.event.contract_digest.is_none());
    let report = report_object(&h, &gate.event);
    assert_eq!(
        report["contract"],
        json!({"state": "unauthenticated", "digest": historical})
    );
    assert!(report["bound"].get("contract").is_none());
    // A strict pass after recovery still becomes verified without historical authority.
    h.set_target("rejected", 500, "req-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    h.set_target("rejected", 422, "target-2");
    let again = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&again);
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn forged_decisions_in_trusted_history_are_invalid_state() {
    let mut h = Harness::new();
    h.record();
    let forged = Event::Approve(Decision {
        proposal: "p-9".into(),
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
    h.original_revision.set(2);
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
    let address = gate.report_digest.clone().unwrap();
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
    h.set_target("pong", -1, "different message");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert_eq!(statuses(&report, "pong"), ["mismatch"]);
    let point = report.points.iter().find(|p| p.point == "pong").unwrap();
    assert_eq!(
        point.outcomes[0].differences[0].path,
        "pong:$.result.error.message"
    );
    // Only an approved contract can turn message comparison off.
    let mut relaxed: serde_json::Value = serde_json::from_str(&contract(1, json!({}))).unwrap();
    relaxed["compare"]["messages"] = json!(false);
    let id = h.propose_contract(&relaxed.to_string()).unwrap();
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
    let report = gate.report_digest.clone().unwrap();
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
    let observations = gate.observations_digest.unwrap();
    h.store.0.borrow_mut().objects.remove(&observations);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn contract_review_refuses_noncanonical_objects_even_at_their_correct_hash() {
    let mut h = Harness::new();
    let text = format!("{}\n", contract(1, status_rules(422)));
    let address = digest(&text);
    h.store
        .lock()
        .unwrap()
        .commit(
            Event::Propose(Proposal {
                id: "p-1".into(),
                at: AT.into(),
                unit: UNIT.into(),
                action: Action::SetContract,
                candidate_digest: None,
                replaces: None,
                contract_digest: Some(address.clone()),
                prior_contract_digest: Some(None),
                policy_digest: None,
                prior_policy_digest: None,
                reason: "review".into(),
            }),
            vec![StagedObject::text(address, text)],
        )
        .unwrap();
    let err = h
        .kernel
        .proposal(ProposalRequest {
            proposal: "p-1".into(),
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
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let mut rules = status_rules(500);
    rules["request-id"]["category"] = json!("excluded");
    rules.as_object_mut().unwrap().remove("request-id");
    let second = h.propose_contract(&contract(2, rules)).unwrap();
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
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let second = h.propose_contract(&contract(2, json!({}))).unwrap();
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
    let report = gate.comparison.unwrap();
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
        h.propose_contract(&contract(1, empty)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let undeclared = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$.stdout"},
        "expected": {"stdout": {"$bytes": ""}}}});
    assert_eq!(
        h.propose_contract(&contract(1, undeclared))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    let whole = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$"},
        "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}}});
    assert!(h.propose_contract(&contract(1, whole)).is_ok());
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
    // Preflight failure: a discovered unit without a baseline.
    let failed = h.gate().event;
    assert!(!failed.passed && failed.plan_digest.is_none() && failed.baseline_digest.is_none());
    let object = report_object(&h, &failed);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator
            .iter_errors(&object)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    assert!(object.get("arm_plan_digest").is_none());
    assert_eq!(object["contract"], json!({"state": "none"}));
    assert!(object.get("original_observations_digest").is_none());
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&id);
    h.set_target("rejected", 422, "target-2");
    let passed = h.gate().event;
    assert!(passed.passed);
    let object = report_object(&h, &passed);
    assert_eq!(
        object["contract"],
        json!({"state": "approved", "digest": passed.contract_digest})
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

fn set_ambiguous_status_target(h: &Harness) {
    *h.target_reply.borrow_mut() = TargetReply::Observation("rejected", ambiguous_status());
}

#[test]
fn signed_report_for_an_ambiguous_exclusion_validates_against_the_evidence_schema() {
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"status": {
                "category": "excluded",
                "selector": {"path": "rejected:$.result.ok{\"status\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    set_ambiguous_status_target(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(
        statuses(gate.comparison.as_ref().unwrap(), "rejected"),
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
fn ambiguous_target_does_not_suppress_expectation_equal_to_baseline_warning() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(500))).unwrap();
    h.approve(&id);
    set_ambiguous_status_target(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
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
        .propose_contract(&contract(
            1,
            json!({"request-id": {
                "category": "may-differ",
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);

    // 1. Identical target -> `may-differ` reports `match` (distinct from `differs-as-allowed`).
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts.get("differs-as-allowed"), None);
    assert_eq!(gate.event.counts["match"], 5);
    assert_eq!(
        statuses(gate.comparison.as_ref().unwrap(), "rejected"),
        ["match", "match"]
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );

    // 2. Allowed sub-path differs -> `differs-as-allowed`, kept distinct from `match`, gate passes.
    h.set_target("rejected", 500, "target-2");
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["differs-as-allowed"], 1);
    assert_eq!(gate.event.counts["match"], 4);
    let report = gate.comparison.unwrap();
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
    h.set_target("rejected", 422, "target-2");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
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
    // Non-vacuity: `may-differ` + `excluded` covering all components evaluates 0 assertions.
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({
                "a": {"category": "excluded", "selector": {"path": "created:$"}},
                "b": {"category": "may-differ", "selector": {"path": "rejected:$.result"}},
                "c": {"category": "excluded", "selector": {"path": "still:$"}},
                "d": {"category": "excluded", "selector": {"path": "pong:$"}},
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
    assert_eq!(gate.comparison.unwrap().assertions(), 0);

    // Baseline reproduction: `may-differ` does not relax original replay.
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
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

    // Multi-point `new_requirement_scenarios` without covering the second point is refused.
    let mut incomplete: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"req": {
            "category": "new-requirement",
            "selector": {"scenario": extra_id, "path": "added:$"},
            "expected": {"result": {"ok": 77}}
        }}),
    ))
    .unwrap();
    incomplete["new_requirement_scenarios"] = json!([extra.to_json()]);
    assert_eq!(
        h.propose_contract(&incomplete.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Covering `added` with `new-requirement` and `ignored` with root `excluded` succeeds.
    let mut doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req": {
                "category": "new-requirement",
                "selector": {"scenario": extra_id, "path": "added:$"},
                "expected": {"result": {"ok": 77}}
            },
            "ign": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    doc["new_requirement_scenarios"] = json!([extra.to_json()]);
    let id = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&id);

    // 1. Target meets expectation -> `meets-requirement`, no baseline on the point.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 77}})).unwrap(),
    );
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "ignored".into()),
        Observation::from_json(&json!({"result": {"ok": "ignored-val"}})).unwrap(),
    );
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["match"], 4);
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["excluded"], 1);
    let report = gate.comparison.unwrap();
    assert_eq!(report.assertions(), 5);
    let added = report.points.iter().find(|p| p.point == "added").unwrap();
    assert!(added.baseline.is_none());
    assert!(added.target.is_some());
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

    // 2. Target fails expectation -> `mismatch` at `added:$.result.ok`.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 88}})).unwrap(),
    );
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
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

    // 3. Missing target observation for baseline-free scenario -> `missing` (incomplete).
    h.extra_target
        .borrow_mut()
        .remove(&(extra_id.clone(), "added".into()));
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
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
                "category": "excluded",
                "selector": {"scenario": multi_id(), "path": "rejected:$"}
            },
            "ign_still": {
                "category": "excluded",
                "selector": {"scenario": multi_id(), "path": "still:$"}
            }
        }),
    ))
    .unwrap();
    conflict_doc["new_requirement_scenarios"] = json!([baseline_scenario.to_json()]);
    let pid = conflict_h
        .propose_contract(&conflict_doc.to_string())
        .unwrap();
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
        .propose_contract(&contract(
            1,
            json!({"status": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.ok{\"status\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    set_ambiguous_status_target(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(
        statuses(gate.comparison.as_ref().unwrap(), "rejected"),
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
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    doc["new_requirement_scenarios"] = json!([extra.to_json()]);
    let id = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&id);

    // 1. Before passing the gate, compare and agent_snapshot evaluate the baseline-free contract.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 88}})).unwrap(),
    );
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "ignored".into()),
        Observation::from_json(&json!({"result": {"ok": "ignored-val"}})).unwrap(),
    );
    let compare = h.kernel.compare(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(compare.baseline_digest.is_none());
    assert!(compare.contract_digest.is_some());
    assert!(!compare.comparison.no_mismatch());
    let snap = h
        .kernel
        .agent_snapshot(UnitRequest { unit: UNIT.into() })
        .unwrap();
    assert_eq!(snap.state.status, UnitStatus::Discovered);
    assert!(snap.comparison.is_some());

    // 2. Target meets requirement -> gate passes and unit transitions Discovered -> Verified.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 77}})).unwrap(),
    );
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert!(gate.event.baseline_digest.is_none());
    assert!(gate.event.original_revision.is_none());
    assert!(gate.event.contract_digest.is_some());
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["excluded"], 1);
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
    assert!(object.get("original_observations_digest").is_none());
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

    // 4. Excluded alone on a zero-baseline scenario is refused at proposal time.
    let mut vacuous_h = Harness::new();
    let mut vacuous_doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "ign_added": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "added:$"}
            },
            "ign_ignored": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    vacuous_doc["new_requirement_scenarios"] = json!([extra.to_json()]);
    assert_eq!(
        vacuous_h
            .propose_contract(&vacuous_doc.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // 5. After history recovery, baseline-free verification is refused (missing baseline is not absent).
    h.store.0.borrow_mut().log.pop();
    h.kernel.recover().unwrap();
    h.kernel.discover().unwrap();
    let id2 = h.propose_contract(&doc.to_string()).unwrap();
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
    let baseline = h.record().recorded.remove(0).baseline_digest;
    let id = h.propose_contract(&contract(1, json!({}))).unwrap();

    // Even a Kernel constructed directly for the agent channel refuses user-only decide/recover.
    let mut agent = Kernel::new_agent(
        Box::new(FakeOriginal {
            revision: h.original_revision.clone(),
            values: h.original.clone(),
            rejected: h.original_rejected.clone(),
            received: h.original_received.clone(),
            scenario_change: h.scenario_change.clone(),
        }),
        Box::new(Target {
            prepare_fails: h.prepare_fails.clone(),
            prepare_calls: h.prepare_calls.clone(),
            revision: h.target_revision.clone(),
            values: h.target_values.clone(),
            extra_target: h.extra_target.clone(),
            target_reply: h.target_reply.clone(),
            run_calls: h.run_calls.clone(),
            checkers: h.checkers.clone(),
            checkers_error: h.checkers_error.clone(),
            check_requests: h.check_requests.clone(),
            run_check: h.run_check.clone(),
            default_compare: h.default_compare.clone(),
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
        agent.agent_files(request()).unwrap_err().code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent.agent_gate(request()).unwrap_err().code,
        ErrorCode::ReviewRequired
    );

    // AgentKernelApi::agent_propose_contract and agent_status remain available in review without leaking digests.
    let summary = agent
        .agent_propose_contract(ProposeContractRequest {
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
    let err = agent.agent_compare(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert!(!err.message.contains("build failed"));
    assert!(!agent.agent_gate(request()).unwrap().passed);

    h.prepare_fails.set(false);
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = agent.agent_compare(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));

    h.store.0.borrow_mut().locked = true;
    let err = agent.agent_gate(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::Locked);
    assert!(!err.message.contains("held"));
    h.store.0.borrow_mut().locked = false;
}

fn policy_doc(revision: u64, hidden: u64, checks: serde_json::Value) -> String {
    json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": UNIT,
        "revision": revision,
        "hidden_count": hidden,
        "checks": checks,
    })
    .to_string()
}

fn approve_policy(h: &mut Harness, revision: u64, hidden: u64) {
    let proposal = h
        .propose_policy(&policy_doc(revision, hidden, json!({})))
        .unwrap();
    h.approve(&proposal);
}

fn hidden_ids(bundle: &serde_json::Value) -> Vec<String> {
    bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

fn partition_keys(h: &Harness) -> Vec<String> {
    h.store
        .0
        .borrow()
        .private
        .keys()
        .filter(|key| key.starts_with("hidden-"))
        .cloned()
        .collect()
}

#[test]
fn gate_policy_approval_lifecycle_review_and_invalidation() {
    let mut h = Harness::new();
    h.record();
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    assert_eq!(h.status().policy_digest, None);

    // Wrong unit and invalid JSON are rejected.
    let bad_unit = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "other-unit",
        "revision": 1
    })
    .to_string();
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: bad_unit,
                reason: "wrong unit".into(),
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
                    r#"{"schema":"urn:ata-protocol:schema:policy:1","unit":"drafts","revision":0}"#
                        .into(),
                reason: "bad revision".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Propose initial policy v1 with hidden = 2 and two checks.
    let v1 = policy_doc(
        1,
        2,
        json!({
            "diff": {
                "kind": "differential",
                "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                "scenarios": "selection",
                "bound": ["policy", "baseline-set"]
            },
            "audit": {
                "kind": "x-audit",
                "checker": {"name": "auditor", "digest": digest("auditor-binary")},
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
    assert_eq!(h.status().policy_digest, None);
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
            .any(|l| l.contains("hidden_count: 0 -> 2"))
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
    assert_eq!(st.policy_digest.as_deref(), Some(p1_digest.as_str()));
    assert_eq!(st.status, UnitStatus::Recorded);
    assert!(
        st.reasons.iter().any(|r| r == "policy changed since gate"),
        "{:?}",
        st.reasons
    );

    // Monotonic revision enforcement: v1 or v3 rejected while v1 is active.
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy_doc(1, 2, json!({})),
                reason: "repeat revision".into(),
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
                reason: "skipped revision".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Revision v2 weakens hidden, drops a bound key, narrows scenarios, and removes a check.
    let v2 = policy_doc(
        2,
        1,
        json!({
            "diff": {
                "kind": "differential",
                "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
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
            .any(|l| l.contains("weakened: hidden count reduced")),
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
    assert_eq!(untrusted.policy_digest, None);
    assert!(
        untrusted
            .reasons
            .iter()
            .any(|r| r.contains(&format!("historical policy {p1_digest} is unauthenticated"))),
        "{:?}",
        untrusted.reasons
    );
}

fn single_id() -> String {
    scenarios()[1].scenario_id.clone()
}

fn x_scenario(input: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{"action": "ping", "input": input}],
        "points": {"pong": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap()
}

fn public_report_json(h: &Harness, gate: &GateEvent) -> serde_json::Value {
    let digest_str = gate.report_digest.as_deref().unwrap();
    let raw = h.store.0.borrow().objects.get(digest_str).unwrap().clone();
    serde_json::from_str(&raw).unwrap()
}

fn assert_zero_hidden_leak(
    h: &mut Harness,
    baseline_digest: &str,
    contract_digest: Option<&str>,
    gate_resp: &GateResponse,
    secret_needles: &[&str],
) {
    let report_digest = gate_resp.event.report_digest.as_deref().unwrap();
    let private_key = format!("gate-{}", &report_digest[7..]);
    let bundle = h.private_bundle(&gate_resp.event);
    let hidden_ids: Vec<String> = bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(!hidden_ids.is_empty());

    let mut forbidden: Vec<String> = hidden_ids;
    forbidden.extend(secret_needles.iter().map(|s| (*s).to_owned()));
    forbidden.push(private_key.clone());

    let data = h.store.0.borrow();
    for (obj_digest, text) in &data.objects {
        if obj_digest == baseline_digest || contract_digest == Some(obj_digest.as_str()) {
            continue;
        }
        for needle in &forbidden {
            assert!(
                !text.contains(needle),
                "public object {obj_digest} leaked {needle:?}: {text}"
            );
        }
    }
    for entry in &data.log {
        let line = entry.to_canonical();
        for needle in &forbidden {
            assert!(
                !line.contains(needle),
                "log entry {} leaked {needle:?}: {line}",
                entry.seq
            );
        }
    }
    drop(data);

    let gate_resp_text = format!(
        "{:?} {:?}",
        gate_resp.event,
        gate_resp.comparison.as_ref().map(|r| r.to_json())
    );
    for needle in &forbidden {
        assert!(
            !gate_resp_text.contains(needle),
            "GateResponse leaked {needle:?}: {gate_resp_text}"
        );
    }

    let agent_st = format!("{:?}", h.agent_status());
    for needle in &forbidden {
        assert!(
            !agent_st.contains(needle),
            "agent_status leaked {needle:?}: {agent_st}"
        );
    }

    let agent_snap = h
        .kernel
        .agent_snapshot(UnitRequest { unit: UNIT.into() })
        .unwrap();
    let snap_text = format!(
        "{:?} {:?}",
        agent_snap.state,
        agent_snap
            .comparison
            .as_ref()
            .map(|res| res.as_ref().map(|r| r.to_json()))
    );
    for needle in &forbidden {
        assert!(
            !snap_text.contains(needle),
            "agent_snapshot leaked {needle:?}: {snap_text}"
        );
    }

    let agent_ver = h.kernel.agent_compare(request()).unwrap();
    let ver_text = agent_ver.to_json().to_string();
    for needle in &forbidden {
        assert!(
            !ver_text.contains(needle),
            "agent_compare leaked {needle:?}: {ver_text}"
        );
    }
}

#[test]
fn gate_policy_rejection_allows_reproposal_and_regating_restores_verified() {
    let mut h = Harness::new();
    h.record();
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);

    let rejected = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
    h.decide(&rejected, false);
    assert_eq!(h.status().policy_digest, None);
    assert_eq!(h.status().status, UnitStatus::Verified);

    let accepted = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
    h.approve(&accepted);
    assert!(h.status().policy_digest.is_some());
    assert_eq!(h.status().status, UnitStatus::Recorded);

    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn hidden_partitioning_uniformity_multipoint_all_and_unsatisfiable() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();

    // 1. Unsatisfiable hidden > eligible scenarios fails before target.prepare.
    let p_unsat = h.propose_policy(&policy_doc(1, 3, json!({}))).unwrap();
    h.approve(&p_unsat);
    h.prepare_calls.set(0);
    let unsat_gate = h.gate();
    assert!(!unsat_gate.event.passed);
    assert_eq!(h.prepare_calls.get(), 0);
    assert!(h.store.0.borrow().private.is_empty());
    let unsat_report = public_report_json(&h, &unsat_gate.event);
    assert!(validator.is_valid(&unsat_report));
    assert_eq!(unsat_report["kernel_checks"]["bindings"], "fail");
    assert!(
        unsat_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("hidden"))
    );

    // 2. Explicit check scenario not eligible in scope fails bindings before target.prepare.
    let missing_id = digest("not in scope");
    let p_missing_scen = h
        .propose_policy(&policy_doc(
            2,
            0,
            json!({
                "bad": {
                    "kind": "differential",
                    "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                    "scenarios": [missing_id],
                    "bound": ["policy"]
                }
            }),
        ))
        .unwrap();
    h.approve(&p_missing_scen);
    h.prepare_calls.set(0);
    let bad_scen_gate = h.gate();
    assert!(!bad_scen_gate.event.passed);
    assert_eq!(h.prepare_calls.get(), 0);
    let bad_scen_report = public_report_json(&h, &bad_scen_gate.event);
    assert!(validator.is_valid(&bad_scen_report));
    assert_eq!(bad_scen_report["kernel_checks"]["bindings"], "fail");

    // 3. hidden = 1 of 2: single target.run with all scenarios in original order,
    //    multi-point scenario kept in one arm, commitment computed before prepare, random sampling.
    //    Each approved policy revision draws a fresh partition.
    let mut revision = 3;
    let mut seen_hidden = std::collections::BTreeSet::new();
    for _ in 0..8 {
        approve_policy(&mut h, revision, 1);
        revision += 1;
        h.run_calls.borrow_mut().clear();
        let gate = h.gate();
        assert!(gate.event.passed, "{:?}", gate.event.reasons);
        assert_eq!(h.run_calls.borrow().len(), 1);
        assert_eq!(h.run_calls.borrow()[0], vec![multi_id(), single_id()]);

        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_eq!(report_json["independence"]["hidden"]["status"], "used");

        let bundle = h.private_bundle(&gate.event);
        let held_ids = hidden_ids(&bundle);
        assert_eq!(held_ids.len(), 1);
        let expected_commitment = digest(canonical_json(&json!(held_ids)).unwrap());
        assert_eq!(
            report_json["independence"]["hidden"]["commitment_digest"],
            expected_commitment
        );
        assert_eq!(bundle["hidden_commitment"], expected_commitment);

        let visible_report = gate.comparison.as_ref().unwrap();
        let held_arm = &report_json["arms"][1];
        assert_eq!(held_arm["kind"], "hidden");
        assert!(held_arm["points"].as_array().unwrap().is_empty());
        if held_ids[0] == multi_id() {
            assert_eq!(visible_report.points.len(), 1);
            assert_eq!(visible_report.points[0].scenario_id, single_id());
            assert_eq!(held_arm["counts"]["match"], 3);
        } else {
            assert_eq!(visible_report.points.len(), 3);
            assert!(
                visible_report
                    .points
                    .iter()
                    .all(|p| p.scenario_id == multi_id())
            );
            assert_eq!(held_arm["counts"]["match"], 1);
        }
        seen_hidden.insert(held_ids.into_iter().next().unwrap());
        if seen_hidden.len() == 2 {
            break;
        }
    }
    assert_eq!(
        seen_hidden.len(),
        2,
        "random_bytes should sample both scenarios over policy revisions"
    );

    // 4. hidden == n (2 of 2): passes with empty visible points and empty public observations.
    approve_policy(&mut h, revision, 2);
    revision += 1;
    let gate_all = h.gate();
    assert!(gate_all.event.passed, "{:?}", gate_all.event.reasons);
    assert!(gate_all.comparison.as_ref().unwrap().points.is_empty());
    assert_eq!(gate_all.event.counts["match"], 4);
    assert_eq!(h.status().status, UnitStatus::Verified);

    let obs_digest = gate_all.event.observations_digest.as_deref().unwrap();
    assert_eq!(h.store.0.borrow().objects[obs_digest], "[]");
    let all_report = public_report_json(&h, &gate_all.event);
    assert!(validator.is_valid(&all_report));
    let orig_digest = all_report["original_observations_digest"].as_str().unwrap();
    assert_eq!(h.store.0.borrow().objects[orig_digest], "[]");
    assert_eq!(all_report["arms"][1]["counts"]["match"], 4);

    // 5. Uniform sampling k=2 from n=4 (2 baseline + 2 new_requirement_scenarios).
    let x1 = x_scenario(10);
    let x2 = x_scenario(11);
    let ok_obs = observation(200, "x-ok");
    h.extra_target
        .borrow_mut()
        .insert((x1.scenario_id.clone(), "pong".into()), ok_obs.clone());
    h.extra_target
        .borrow_mut()
        .insert((x2.scenario_id.clone(), "pong".into()), ok_obs.clone());
    let contract_4 = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": false},
        "rules": {
            "x1-req": {
                "category": "new-requirement",
                "selector": {"scenario": x1.scenario_id, "path": "pong:$"},
                "expected": ok_obs.to_json()
            },
            "x2-req": {
                "category": "new-requirement",
                "selector": {"scenario": x2.scenario_id, "path": "pong:$"},
                "expected": ok_obs.to_json()
            }
        },
        "new_requirement_scenarios": [x1.to_json(), x2.to_json()]
    })
    .to_string();
    let c1 = h.propose_contract(&contract_4).unwrap();
    h.approve(&c1);
    let mut subsets = std::collections::BTreeSet::new();
    for _ in 0..8 {
        approve_policy(&mut h, revision, 2);
        revision += 1;
        let gate = h.gate();
        assert!(gate.event.passed, "{:?}", gate.event.reasons);
        let ids = hidden_ids(&h.private_bundle(&gate.event));
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        subsets.insert(ids);
    }
    assert!(subsets.len() > 1);
}

#[test]
fn hidden_early_abort_sets_not_run_and_keeps_secrecy() {
    let validator = evidence_validator();
    for prepare_fails in [true, false] {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
        h.approve(&p);

        if prepare_fails {
            h.prepare_fails.set(true);
        } else {
            *h.target_reply.borrow_mut() = TargetReply::Crash;
        }

        let gate = h.gate();
        assert!(!gate.event.passed);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_eq!(report_json["independence"]["hidden"]["status"], "not-run");
        assert_eq!(report_json["arms"][1]["kind"], "hidden");
        assert!(
            report_json["arms"][1]["reason"]
                .as_str()
                .is_some_and(|r| !r.is_empty())
        );

        let bundle = h.private_bundle(&gate.event);
        assert!(bundle["full_plan"]["arms"].as_array().unwrap().len() == 2);
        if prepare_fails {
            assert!(bundle["full_target_observations"].is_null());
            h.prepare_fails.set(false);
            // Reset target so agent_compare doesn't hit Crash before checking zero leak
        } else {
            *h.target_reply.borrow_mut() = TargetReply::Values;
        }
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[]);
    }
}

#[test]
fn hidden_secrecy_negative_controls_on_mismatch_missing_failure_and_unapplied() {
    let validator = evidence_validator();

    // 1. Mismatch in hidden arm (hidden == 2 so both scenarios are hidden).
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        let secret_val = "secret-mismatch-val-991";
        *h.target_reply.borrow_mut() =
            TargetReply::Observation("pong", observation(999, secret_val));
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(
            gate.event
                .reasons
                .iter()
                .any(|r| r == "hidden arm failed comparison")
        );
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_eq!(report_json["independence"]["hidden"]["status"], "used");
        assert_eq!(
            report_json["arms"][1]["reason"],
            "hidden arm failed comparison"
        );
        let bundle = h.private_bundle(&gate.event);
        assert!(bundle.to_string().contains(secret_val));
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[secret_val]);
        // agent_gate returns safe generic hidden failure reason with zero hidden details.
        let agent_gate_resp = h.kernel.agent_gate(request()).unwrap();
        assert!(!agent_gate_resp.passed);
        assert_eq!(agent_gate_resp.reasons, ["hidden verification failed"]);
        assert!(!agent_gate_resp.requires_human);
        assert!(agent_gate_resp.next_command.is_none());
        assert!(!format!("{agent_gate_resp:?}").contains(secret_val));
    }

    // 2. Missing point in hidden arm.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        *h.target_reply.borrow_mut() = TargetReply::Drop("rejected");
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(
            gate.event
                .reasons
                .iter()
                .any(|r| r == "hidden observations are incomplete")
        );
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[]);
    }

    // 3. Failure reported for hidden scenario.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        *h.target_reply.borrow_mut() = TargetReply::Fail;
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        let bundle = h.private_bundle(&gate.event);
        assert!(bundle.to_string().contains("connection dropped"));
        assert_zero_hidden_leak(
            &mut h,
            &baseline_digest,
            None,
            &gate,
            &["connection dropped"],
        );
    }

    // 4. Unapplied rule & rule warning on hidden scenario stay in private bundle only.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        let rule_id = "secret-unapplied-rule";
        let c_text = contract(
            1,
            json!({
                rule_id: {
                    "category": "may-differ",
                    "selector": {"scenario": single_id(), "path": "pong:$.result.ok{\"nonexistent\"}"}
                }
            }),
        );
        let c_id = h.propose_contract(&c_text).unwrap();
        h.approve(&c_id);
        let contract_digest = h.status().contract_digest.unwrap();
        let gate = h.gate();
        assert!(gate.event.passed, "{:?}", gate.event.reasons);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        let bundle = h.private_bundle(&gate.event);
        assert_eq!(
            bundle["full_report"]["arms"][1]["unapplied"],
            json!([rule_id])
        );
        assert_zero_hidden_leak(
            &mut h,
            &baseline_digest,
            Some(&contract_digest),
            &gate,
            &[rule_id],
        );
    }
}

#[test]
fn configured_checks_verification_and_negative_controls() {
    let validator = evidence_validator();
    let checker_id = ComponentIdentity {
        name: "ext-diff".into(),
        version: "1.0.0".into(),
        digest: digest("ext-diff-binary"),
    };

    let make_policy = |revision: u64, hidden: u64, bound: serde_json::Value| {
        policy_doc(
            revision,
            hidden,
            json!({
                "diff-check": {
                    "kind": "differential",
                    "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                    "scenarios": "selection",
                    "bound": bound
                }
            }),
        )
    };

    // 1. Passing check with hidden > 0: checker receives ALL eligible_ids, item stamped & redacted.
    let mut h = Harness::new();
    let baseline_digest = h.record().recorded.remove(0).baseline_digest;
    *h.checkers.borrow_mut() = vec![checker_id.clone()];
    let p1 = h
        .propose_policy(&make_policy(
            1,
            1,
            json!(["policy", "baseline-set", "prepared.target"]),
        ))
        .unwrap();
    h.approve(&p1);
    let prepared_digest = digest("prepared-target");
    {
        let checker = checker_id.clone();
        let prep = prepared_digest.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let mut bound = req.kernel_bound.clone();
            bound.insert("prepared.target".into(), prep.clone());
            // Chatty checker claim mentions every scenario id (including hidden!).
            let claim = format!("verified scenarios {}", req.scenario_ids.join(", "));
            Ok(EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim,
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Pass,
            })
        }));
    }
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let req = h.check_requests.borrow()[0].clone();
    let mut expected_ids = vec![multi_id(), single_id()];
    expected_ids.sort();
    assert_eq!(
        req.scenario_ids, expected_ids,
        "checker must receive full selection, never arm membership"
    );
    let report_json = public_report_json(&h, &gate.event);
    assert!(validator.is_valid(&report_json));
    assert_eq!(report_json["items"].as_array().unwrap().len(), 1);
    assert_eq!(report_json["items"][0]["check"], "diff-check");
    assert_eq!(report_json["items"][0]["status"], "pass");
    assert_eq!(report_json["items"][0]["claim"], "configured check passed");
    let bundle = h.private_bundle(&gate.event);
    assert!(
        bundle["full_report"]["items"][0]["claim"]
            .as_str()
            .unwrap()
            .contains(&expected_ids[0])
    );
    assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[]);

    // 2. Failing check (EvidenceStatus::Fail) fails gate even when behavioral points match 100%,
    //    and redacts chatty claim in both public items and GateEvent.reasons.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        *h.checkers.borrow_mut() = vec![checker_id.clone()];
        let p1 = h
            .propose_policy(&make_policy(
                1,
                1,
                json!(["policy", "baseline-set", "prepared.target"]),
            ))
            .unwrap();
        h.approve(&p1);
        let checker = checker_id.clone();
        let prep = prepared_digest.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let mut bound = req.kernel_bound.clone();
            bound.insert("prepared.target".into(), prep.clone());
            Ok(EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim: format!("failed on secret-claim-99 {}", req.scenario_ids[0]),
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Fail,
            })
        }));
        let fail_gate = h.gate();
        assert!(!fail_gate.event.passed);
        assert_eq!(fail_gate.event.counts["match"], 4);
        assert!(
            fail_gate
                .event
                .reasons
                .iter()
                .any(|r| r == "check \"diff-check\" failed")
        );
        let fail_report = public_report_json(&h, &fail_gate.event);
        assert!(validator.is_valid(&fail_report));
        assert_eq!(fail_report["items"][0]["status"], "fail");
        assert_eq!(fail_report["items"][0]["claim"], "configured check failed");
        let bundle = h.private_bundle(&fail_gate.event);
        assert!(
            bundle["full_report"]["items"][0]["claim"]
                .as_str()
                .unwrap()
                .contains("secret-claim-99")
        );
        assert_zero_hidden_leak(
            &mut h,
            &baseline_digest,
            None,
            &fail_gate,
            &["secret-claim-99"],
        );
    }

    // 3. run_check Err fails gate and records redacted not-run item.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        *h.checkers.borrow_mut() = vec![checker_id.clone()];
        let p1 = h
            .propose_policy(&make_policy(
                1,
                1,
                json!(["policy", "baseline-set", "prepared.target"]),
            ))
            .unwrap();
        h.approve(&p1);
        *h.run_check.borrow_mut() = Some(Box::new(|req| {
            Err(SideError {
                message: format!("crashed on {}", req.scenario_ids[0]),
            })
        }));
        let err_gate = h.gate();
        assert!(!err_gate.event.passed);
        let err_report = public_report_json(&h, &err_gate.event);
        assert!(validator.is_valid(&err_report));
        assert_eq!(err_report["items"][0]["status"], "not-run");
        assert_eq!(err_report["items"][0]["claim"], "configured check not run");
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &err_gate, &["crashed on"]);
    }

    // 4. target.prepare failing emits not-run item when checker exists.
    h.prepare_fails.set(true);
    let prep_fail_gate = h.gate();
    assert!(!prep_fail_gate.event.passed);
    let prep_fail_report = public_report_json(&h, &prep_fail_gate.event);
    assert!(validator.is_valid(&prep_fail_report));
    assert_eq!(prep_fail_report["items"][0]["status"], "not-run");
    assert_eq!(
        prep_fail_report["items"][0]["claim"],
        "configured check not run"
    );
    h.prepare_fails.set(false);

    // 5. Passing differential check NEVER clears a behavioral mismatch, and is still recorded!
    {
        let checker = checker_id.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let bound = req
                .bound_keys
                .iter()
                .filter_map(|k| req.kernel_bound.get(k).map(|v| (k.clone(), v.clone())))
                .collect();
            Ok(EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim: "differential passed".into(),
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Pass,
            })
        }));
    }
    let p2 = h
        .propose_policy(&make_policy(2, 0, json!(["policy", "baseline-set"])))
        .unwrap();
    h.approve(&p2);
    h.set_target("pong", 999, "bad");
    let mismatch_gate = h.gate();
    assert!(!mismatch_gate.event.passed);
    let mismatch_report = public_report_json(&h, &mismatch_gate.event);
    assert!(validator.is_valid(&mismatch_report));
    assert_eq!(mismatch_report["items"][0]["status"], "pass");
    assert!(
        mismatch_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("mismatches"))
    );
    *h.target_values.borrow_mut() = original_values();

    // 6. Passing differential check NEVER satisfies non-vacuity when all points are excluded.
    let oos_contract = contract(
        1,
        json!({
            "skip-created": {"category": "excluded", "selector": {"path": "created:$"}},
            "skip-rejected": {"category": "excluded", "selector": {"path": "rejected:$"}},
            "skip-still": {"category": "excluded", "selector": {"path": "still:$"}},
            "skip-pong": {"category": "excluded", "selector": {"path": "pong:$"}}
        }),
    );
    let c_oos = h.propose_contract(&oos_contract).unwrap();
    h.approve(&c_oos);
    let vacuous_gate = h.gate();
    assert!(!vacuous_gate.event.passed);
    assert!(
        vacuous_gate
            .event
            .reasons
            .iter()
            .any(|r| r == "the report evaluates no behavioral assertion")
    );
    let vacuous_report = public_report_json(&h, &vacuous_gate.event);
    assert!(validator.is_valid(&vacuous_report));
    assert_eq!(vacuous_report["items"][0]["status"], "pass");

    // 7. Tampered / relabeled EvidenceItems are rejected.
    let tampered_cases: [fn(&mut EvidenceItem); 9] = [
        |item| item.check = Some("other-check".into()),
        |item| item.check = None,
        |item| item.kind = "x-other".into(),
        |item| item.checker.digest = digest("tampered-checker"),
        |item| item.scenarios_digest = digest("tampered-scenarios"),
        |item| {
            item.bound
                .insert("policy".into(), digest("wrong-policy-digest"));
        },
        |item| {
            item.bound.remove("baseline-set");
        },
        |item| {
            item.bound
                .insert("contract".into(), digest("extra-bound-key"));
        },
        |item| item.claim.clear(),
    ];
    for tamper in tampered_cases {
        let checker = checker_id.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let bound = req
                .bound_keys
                .iter()
                .filter_map(|k| req.kernel_bound.get(k).map(|v| (k.clone(), v.clone())))
                .collect();
            let mut item = EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim: "ok".into(),
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Pass,
            };
            tamper(&mut item);
            Ok(item)
        }));
        let tampered_gate = h.gate();
        assert!(!tampered_gate.event.passed);
        assert!(
            tampered_gate
                .event
                .reasons
                .iter()
                .any(|r| r.contains("returned invalid or mismatched evidence item")),
            "{:?}",
            tampered_gate.event.reasons
        );
    }

    // 8. Unknown checker in policy.checks fails gate.
    h.checkers.borrow_mut().clear();
    let unknown_checker_gate = h.gate();
    assert!(!unknown_checker_gate.event.passed);
    assert!(
        unknown_checker_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("unknown checker"))
    );

    // 9. A checker whose identity changed after approval is never run and fails the gate.
    *h.checkers.borrow_mut() = vec![ComponentIdentity {
        digest: digest("always-pass-binary"),
        ..checker_id.clone()
    }];
    h.check_requests.borrow_mut().clear();
    let swapped_gate = h.gate();
    assert!(!swapped_gate.event.passed);
    assert!(
        swapped_gate.event.reasons.iter().any(|r| r
            == &format!(
                "check \"diff-check\" pins checker \"ext-diff\" at {}, but the target declares {}",
                checker_id.digest,
                digest("always-pass-binary")
            )),
        "{:?}",
        swapped_gate.event.reasons
    );
    assert!(h.check_requests.borrow().is_empty());
}

#[test]
fn hidden_redacts_non_id_run_errors_and_isolates_wildcard_rule_warnings_and_unapplied() {
    let validator = evidence_validator();

    // 1. target.run error without a 71-char scenario_id is still unconditionally redacted when hidden > 0.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
        h.approve(&p);
        *h.target_reply.borrow_mut() = TargetReply::Crash;
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(gate.event.reasons.iter().any(|r| r == "target.run failed"));
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        let bundle = h.private_bundle(&gate.event);
        assert!(
            bundle["full_report"]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r.as_str().unwrap().contains("driver crashed"))
        );
        *h.target_reply.borrow_mut() = TargetReply::Values;
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &["driver crashed"]);
    }

    // 2. Wildcard rule (scenario omitted) targeting pong:$.result.ok{"status"} must NOT leak
    //    into visible warnings or unapplied when single_id() is hidden.
    {
        let mut h = Harness::new();
        h.record();
        let p = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
        h.approve(&p);
        let c_id = h
            .propose_contract(&contract(
                1,
                json!({
                    "pong-wild": {
                        "category": "may-differ",
                        "selector": {"path": "pong:$.result.ok{\"status\"}"}
                    }
                }),
            ))
            .unwrap();
        h.approve(&c_id);

        // Duplicate "status" map key (distinguished only by native note) on pong triggers a selector
        // ambiguity warning solely on single_id().
        let dup_obs = Observation::from_json(&json!({
            "result": {"ok": {"$map": [
                ["status", 200],
                [{"$string": "status", "native": "alt"}, 201],
                ["id", "req-1"]
            ]}}
        }))
        .unwrap();
        *h.target_reply.borrow_mut() = TargetReply::Observation("pong", dup_obs);

        // Re-draw through policy revisions until single_id() is selected as the hidden arm.
        let mut saw_single_hidden = false;
        for revision in 2..10 {
            approve_policy(&mut h, revision, 1);
            let gate = h.gate();
            let bundle = h.private_bundle(&gate.event);
            let held_id = bundle["hidden_ids"][0].as_str().unwrap();
            if held_id == single_id() {
                saw_single_hidden = true;
                assert!(!gate.event.passed);
                let report_json = public_report_json(&h, &gate.event);
                assert!(validator.is_valid(&report_json));
                assert!(
                    report_json["warnings"].as_array().unwrap().is_empty(),
                    "wildcard warning on hidden arm must not leak into public warnings: {report_json}"
                );
                assert_eq!(
                    report_json["arms"][0]["unapplied"],
                    json!(["pong-wild"]),
                    "visible arm did not see pong, so pong-wild must stay unapplied on visible arm"
                );
                assert!(
                    bundle["full_report"]["arms"][1]["warnings"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|w| w.as_str().unwrap().contains("pong-wild"))
                );
                // agent_compare also reports pong-wild in unapplied (matching visible arm only) and no warnings.
                let agent_ver = h.kernel.agent_compare(request()).unwrap();
                assert_eq!(agent_ver.unapplied, vec!["pong-wild"]);
                assert!(agent_ver.warnings.is_empty());
                break;
            }
        }
        assert!(saw_single_hidden);
    }

    // 3. A corrupted partition record fails closed in agent_compare, agent_snapshot, and gate,
    //    and is never replaced by a new draw.
    {
        let mut h = Harness::new();
        h.record();
        approve_policy(&mut h, 1, 1);
        assert!(h.gate().event.passed);
        let [key] = partition_keys(&h).try_into().unwrap();
        let original: serde_json::Value =
            serde_json::from_str(&h.store.0.borrow().private[&key]).unwrap();

        let mut variants: Vec<serde_json::Value> = [
            json!([]),
            json!(["not-a-digest"]),
            json!([single_id(), single_id()]),
            json!([single_id(), multi_id()]),
            json!([digest("not in scope")]),
            json!("bad-type"),
        ]
        .into_iter()
        .map(|bad_ids| {
            let mut record = original.clone();
            record["hidden_ids"] = bad_ids;
            record
        })
        .collect();
        let mut rebound = original.clone();
        rebound["binding"]["unit"] = json!("other-unit");
        variants.push(rebound);

        for record in variants {
            let text = canonical_json(&record).unwrap();
            h.store
                .0
                .borrow_mut()
                .private
                .insert(key.clone(), text.clone());
            assert_eq!(
                h.kernel.agent_compare(request()).unwrap_err().code,
                ErrorCode::InvalidStateFile
            );
            assert_eq!(
                h.kernel
                    .agent_snapshot(request())
                    .unwrap()
                    .comparison
                    .unwrap()
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidStateFile
            );
            let gate = h.gate();
            assert!(!gate.event.passed);
            assert_eq!(
                public_report_json(&h, &gate.event)["kernel_checks"]["bindings"],
                "fail"
            );
            assert_eq!(h.store.0.borrow().private[&key], text);
            assert_eq!(partition_keys(&h), vec![key.clone()]);
        }
    }
}

#[test]
fn hidden_partition_persists_across_gates_until_bound_inputs_change() {
    let mut h = Harness::new();
    h.record();
    approve_policy(&mut h, 1, 1);
    // Before the first gate draws the partition, the agent sees no point at all.
    assert!(h.kernel.agent_compare(request()).unwrap().points.is_empty());

    let first = h.gate();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    let commitment =
        public_report_json(&h, &first.event)["independence"]["hidden"]["commitment_digest"].clone();
    let [held] = hidden_ids(&h.private_bundle(&first.event))
        .try_into()
        .unwrap();

    // Fail the hidden arm on every later gate: a hidden failure never re-draws.
    let held_point = if held == single_id() {
        "pong"
    } else {
        "created"
    };
    *h.target_reply.borrow_mut() = TargetReply::Observation(held_point, observation(500, "wrong"));
    let mut agent_seen = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(
            gate.event
                .reasons
                .iter()
                .any(|r| r == "hidden arm failed comparison")
        );
        assert_eq!(
            public_report_json(&h, &gate.event)["independence"]["hidden"]["commitment_digest"],
            commitment
        );
        let report = h.kernel.agent_compare(request()).unwrap();
        agent_seen.extend(report.points.iter().map(|p| p.scenario_id.clone()));
    }
    assert!(!agent_seen.is_empty());
    assert!(
        !agent_seen.contains(&held),
        "agent compare views must never cover the hidden scenario"
    );
    assert_eq!(partition_keys(&h).len(), 1);

    // A user-approved policy revision binds new inputs and draws its own partition.
    approve_policy(&mut h, 2, 1);
    h.gate();
    assert_eq!(partition_keys(&h).len(), 2);
}

#[test]
fn contract_review_notes_error_native_relaxation_and_rejects_native_selector_when_disabled() {
    let mut h = Harness::new();
    h.record();

    let invalid = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": false},
        "rules": {
            "native-rule": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.error.native"}
            }
        }
    });
    let err = h.propose_contract(&invalid.to_string()).unwrap_err();
    assert!(err.message.contains("native selector"), "{err:?}");

    let relaxed = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": false},
        "rules": {}
    });
    let id = h.propose_contract(&relaxed.to_string()).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: id })
        .unwrap()
        .review
        .join("\n");
    assert!(review.contains("error_native true -> false"), "{review}");
    assert!(
        review.contains("relaxed: native error names are no longer compared"),
        "{review}"
    );
}

#[test]
fn tool_compare_applies_without_contract_and_unit_contract_overrides_it() {
    let mut h = Harness::new();
    // Original produces an error at the "rejected" point; target produces the same kind with
    // a different native error name and message.
    *h.original_rejected.borrow_mut() = Some(
        Observation::from_json(&json!({
            "result": {"error": {"kind": "error", "native": "ValueError", "message": "bad input"}}
        }))
        .unwrap(),
    );
    *h.target_reply.borrow_mut() = TargetReply::Observation(
        "rejected",
        Observation::from_json(&json!({
            "result": {"error": {"kind": "error", "native": "InvalidInput", "message": "different"}}
        }))
        .unwrap(),
    );
    h.record();

    // Without tool compare, default exact settings apply and comparison fails.
    let cmp_default = h.kernel.compare(request()).unwrap();
    assert_eq!(
        cmp_default.comparison_in_force,
        ComparisonInForce {
            settings: CompareSettings::default(),
            source: ComparisonSource::Default,
        }
    );
    assert_eq!(cmp_default.errors_checked_by_kind_only, 0);
    assert!(!cmp_default.comparison.no_mismatch());

    // With tool compare relaxing messages and error_native, compare and gate pass without a unit contract.
    let tool_settings = CompareSettings {
        key_order: true,
        messages: false,
        error_native: false,
    };
    h.default_compare.set(Some(tool_settings));

    let cmp_tool = h.kernel.compare(request()).unwrap();
    assert_eq!(
        cmp_tool.comparison_in_force,
        ComparisonInForce {
            settings: tool_settings,
            source: ComparisonSource::Tool,
        }
    );
    assert_eq!(cmp_tool.errors_checked_by_kind_only, 1);
    assert!(cmp_tool.comparison.no_mismatch());

    let gate_tool = h.gate();
    assert!(gate_tool.event.passed, "{:?}", gate_tool.event.reasons);
    assert_eq!(
        gate_tool.comparison_in_force,
        ComparisonInForce {
            settings: tool_settings,
            source: ComparisonSource::Tool,
        }
    );
    assert_eq!(gate_tool.errors_checked_by_kind_only, 1);

    // An approved unit contract overrides the tool comparison settings, and initial contract
    // review diffs against the tool comparison settings.
    let strict_contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": false, "error_native": true},
        "rules": {}
    });
    let id = h.propose_contract(&strict_contract.to_string()).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest {
            proposal: id.clone(),
        })
        .unwrap()
        .review
        .join("\n");
    assert!(
        review.contains("messages false -> false, error_native false -> true"),
        "{review}"
    );
    assert!(!review.contains("relaxed:"), "{review}");
    h.approve(&id);

    let cmp_contract = h.kernel.compare(request()).unwrap();
    assert_eq!(
        cmp_contract.comparison_in_force,
        ComparisonInForce {
            settings: CompareSettings {
                key_order: true,
                messages: false,
                error_native: true,
            },
            source: ComparisonSource::Contract,
        }
    );
    assert_eq!(cmp_contract.errors_checked_by_kind_only, 0);
    assert!(!cmp_contract.comparison.no_mismatch());

    let gate_contract = h.gate();
    assert!(!gate_contract.event.passed);
    assert_eq!(
        gate_contract.comparison_in_force.source,
        ComparisonSource::Contract
    );
    assert_eq!(gate_contract.errors_checked_by_kind_only, 0);
}

#[test]
fn snapshot_lifecycle_provenance_and_channel_enforcement() {
    let store = MemoryStore::default();
    let original = Rc::new(RefCell::new(original_values()));
    let target_values = Rc::new(RefCell::new(original_values()));
    let mut kernel = Kernel::new(
        Box::new(FakeOriginal {
            revision: Rc::new(Cell::new(1)),
            values: original,
            rejected: Rc::new(RefCell::new(None)),
            received: Rc::new(RefCell::new(None)),
            scenario_change: Rc::new(Cell::new(ScenarioChange::None)),
        }),
        Box::new(Target {
            prepare_fails: Rc::new(Cell::new(false)),
            prepare_calls: Rc::new(Cell::new(0)),
            revision: Rc::new(Cell::new(1)),
            values: target_values,
            extra_target: Rc::new(RefCell::new(BTreeMap::new())),
            target_reply: Rc::new(RefCell::new(TargetReply::Values)),
            run_calls: Rc::new(RefCell::new(Vec::new())),
            checkers: Rc::new(RefCell::new(Vec::new())),
            checkers_error: Rc::new(RefCell::new(None)),
            check_requests: Rc::new(RefCell::new(Vec::new())),
            run_check: Rc::new(RefCell::new(None)),
            default_compare: Rc::new(Cell::new(None)),
        }),
        Box::new(BuiltinComparator),
        Box::new(store.clone()),
        Box::new(|| AT.to_owned()),
    );

    let snap1_text = r#"{"files":[],"manifest":"sha256:0000000000000000000000000000000000000000000000000000000000000001","schema":"urn:ata-protocol:schema:tool-snapshot:0"}"#;
    let snap1_digest = digest(snap1_text);
    kernel
        .init(InitRequest {
            tool: None,
            manifest: Some("tools/local/ata-tool.json".into()),
            source: Some("original".into()),
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: true,
            initial_snapshot: Some(SnapshotCommit {
                snapshot_digest: snap1_digest.clone(),
                objects: vec![StagedObject::text(snap1_digest.clone(), snap1_text.into())],
            }),
        })
        .unwrap();
    kernel.discover().unwrap();
    kernel.record(RecordRequest { units: None }).unwrap();

    let gate1 = kernel.gate(request()).unwrap();
    assert!(gate1.event.passed);
    assert_eq!(gate1.source, "original");
    assert_eq!(
        gate1.tool,
        ToolProvenance {
            origin: ToolOrigin::Manifest,
            reference: "tools/local/ata-tool.json".into(),
            snapshotted: true,
            snapshot_digest: Some(snap1_digest.clone()),
            snapshot_replaced: false,
            replacement_count: 0,
        }
    );

    // Replace snapshot via local user channel.
    let snap2_text = r#"{"files":[],"manifest":"sha256:0000000000000000000000000000000000000000000000000000000000000002","schema":"urn:ata-protocol:schema:tool-snapshot:0"}"#;
    let snap2_digest = digest(snap2_text);
    let replaced = kernel
        .replace_snapshot(SnapshotRequest {
            commit: SnapshotCommit {
                snapshot_digest: snap2_digest.clone(),
                objects: vec![StagedObject::text(snap2_digest.clone(), snap2_text.into())],
            },
        })
        .unwrap();
    assert_eq!(replaced.snapshot_digest, snap2_digest);
    assert_eq!(replaced.replaces, snap1_digest);
    assert_eq!(replaced.replacement_count, 1);

    let gate2 = kernel.gate(request()).unwrap();
    assert_eq!(gate2.tool.snapshot_digest, Some(snap2_digest.clone()));
    assert!(gate2.tool.snapshot_replaced);
    assert_eq!(gate2.tool.replacement_count, 1);

    // Agent channel must NEVER be allowed to replace snapshots.
    kernel.restrict_to_agent();
    let err = kernel
        .replace_snapshot(SnapshotRequest {
            commit: SnapshotCommit {
                snapshot_digest: snap2_digest,
                objects: Vec::new(),
            },
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}

#[test]
fn unsupported_source_unit_is_skipped_on_bulk_record_and_refused_on_explicit_ops() {
    let store = MemoryStore::default();
    let original = Rc::new(RefCell::new(original_values()));
    let target_values = Rc::new(RefCell::new(original_values()));
    let mut kernel = Kernel::new(
        Box::new(FakeOriginal {
            revision: Rc::new(Cell::new(1)),
            values: original,
            rejected: Rc::new(RefCell::new(None)),
            received: Rc::new(RefCell::new(None)),
            scenario_change: Rc::new(Cell::new(ScenarioChange::None)),
        }),
        Box::new(Target {
            prepare_fails: Rc::new(Cell::new(false)),
            prepare_calls: Rc::new(Cell::new(0)),
            revision: Rc::new(Cell::new(1)),
            values: target_values,
            extra_target: Rc::new(RefCell::new(BTreeMap::new())),
            target_reply: Rc::new(RefCell::new(TargetReply::Values)),
            run_calls: Rc::new(RefCell::new(Vec::new())),
            checkers: Rc::new(RefCell::new(Vec::new())),
            checkers_error: Rc::new(RefCell::new(None)),
            check_requests: Rc::new(RefCell::new(Vec::new())),
            run_check: Rc::new(RefCell::new(None)),
            default_compare: Rc::new(Cell::new(None)),
        }),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| AT.to_owned()),
    );

    // Pin session to "other-src" while FakeOriginal discovers UNIT with source "original".
    kernel
        .init(InitRequest {
            tool: Some("test".into()),
            manifest: None,
            source: Some("other-src".into()),
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: false,
            initial_snapshot: None,
        })
        .unwrap();
    kernel.discover().unwrap();

    let status = kernel.status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status.units.len(), 1);
    assert_eq!(status.units[0].status, UnitStatus::NotSupported);
    assert_eq!(status.units[0].source, "original");
    assert!(
        status.units[0].reasons[0].contains("session is pinned to source `other-src`"),
        "{:?}",
        status.units[0].reasons
    );

    // Bulk record skips unsupported units.
    let bulk = kernel.record(RecordRequest { units: None }).unwrap();
    assert!(bulk.recorded.is_empty());
    assert!(bulk.pending.is_empty());

    // Explicit operations return UnsupportedSource.
    assert_eq!(
        kernel
            .record(RecordRequest {
                units: Some(vec![UNIT.into()])
            })
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.gate(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.compare(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.files(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.baseline(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );

    // Agent status reports NotSupported with reason, and agent_snapshot does not run compare.
    let agent_states = kernel.agent_status(StatusRequest { unit: None }).unwrap();
    assert_eq!(agent_states[0].status, UnitStatus::NotSupported);
    assert!(!agent_states[0].reasons.is_empty());
    let snap = kernel.agent_snapshot(request()).unwrap();
    assert_eq!(snap.state.status, UnitStatus::NotSupported);
    assert!(snap.comparison.is_none());
}
