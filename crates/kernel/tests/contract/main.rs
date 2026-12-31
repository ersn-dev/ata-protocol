//! Kernel trust and comparison contracts over isolated in-memory sides and state.
//!
//! The sides are deliberately shape-free: the scenarios' steps are opaque action names and
//! the kernel sees only `(scenario_id, point)` keys, components and observation values.
//!
//! Shared harness lives here; each sibling module maps to the kernel `src/` module whose
//! behavior it exercises.

mod agent;
mod decisions;
mod gate;
mod hidden_view;
mod latest;
mod ledger;
mod plan;
mod record;
mod reproduce;
mod review;
mod support;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_types::api::*;
use ata_types::compare::{ComparisonInForce, ComparisonSource};
use ata_types::contract::CompareSettings;
use ata_types::json::{canonical_json, digest, serde_json::json};
use ata_types::policy::ToolPolicyDefaults;
use ata_types::scenario::{ExecutionReply, Failure, Observation, PointObservation, Scenario};
use ata_types::sides::{
    CheckerRequest, ComponentIdentity, EvidenceItem, EvidenceStatus, OriginalSide,
    PrerequisiteResult, SideError, SideIdentity, TargetSide,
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
    /// The next gate events are not committed, as when the store fails.
    fail_gate_commit: bool,
    locked: bool,
    object_reads: Cell<usize>,
}

#[derive(Clone, Default)]
struct MemoryStore(Rc<RefCell<Data>>);

/// What a person confirms who reviews the store as it is.
fn reviewed(store: &MemoryStore) -> RecoverRequest {
    let data = store.0.borrow();
    let mut events = data.log.iter().rev();
    RecoverRequest {
        session: digest(data.session.as_ref().unwrap().to_canonical()),
        snapshot: events.find_map(|line| match &line.event {
            Event::Snapshot(event) => Some(event.snapshot_digest.clone()),
            _ => None,
        }),
    }
}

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
            manifest_name: config.manifest_name,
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
        let reads = &self.0.0.borrow().object_reads;
        reads.set(reads.get() + 1);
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

    fn store_objects(&mut self, objects: Vec<StagedObject>) -> Result<(), ApiError> {
        let mut data = self.0.0.borrow_mut();
        for object in objects {
            assert_eq!(object.digest, digest(&object.bytes));
            let text = String::from_utf8(object.bytes).expect("test objects are UTF-8");
            data.objects.entry(object.digest).or_insert(text);
        }
        Ok(())
    }

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        self.store_objects(objects)?;
        let mut data = self.0.0.borrow_mut();
        if data.fail_gate_commit && matches!(event, Event::Gate(_)) {
            return Err(ApiError {
                code: ErrorCode::StorageFailure,
                message: "the gate event is not written".into(),
            });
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
    prerequisites: Rc<RefCell<BTreeMap<String, PrerequisiteResult>>>,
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

    fn pool(&mut self, unit: String) -> Result<Vec<Scenario>, SideError> {
        assert_eq!(unit, UNIT);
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
        Ok(scenarios)
    }

    fn run_scenarios(
        &mut self,
        unit: String,
        _source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        assert_eq!(unit, UNIT);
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
        reply.observations.retain(|record| {
            scenarios
                .iter()
                .any(|s| s.scenario_id == record.scenario_id)
        });
        Ok((self.revision.get().to_string(), reply))
    }

    fn required_commands(
        &mut self,
        source: &str,
    ) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        assert_eq!(source, "original");
        Ok(self.prerequisites.borrow().clone())
    }
}

/// Target prerequisite results, or the error message of a failed check.
type Prerequisites = Result<BTreeMap<String, String>, String>;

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
    default_policy: Rc<RefCell<Option<ToolPolicyDefaults>>>,
    default_compare: Rc<Cell<Option<CompareSettings>>>,
    prerequisites: Rc<RefCell<Prerequisites>>,
}

impl TargetSide for Target {
    fn default_policy(&self, _source: &str) -> Option<ToolPolicyDefaults> {
        self.default_policy.borrow().clone()
    }
    fn required_commands(&mut self) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        self.prerequisites
            .borrow()
            .clone()
            .map(|results| {
                results
                    .into_iter()
                    .map(|(name, stdout)| {
                        (
                            name,
                            PrerequisiteResult {
                                stdout,
                                ruled: false,
                            },
                        )
                    })
                    .collect()
            })
            .map_err(|message| SideError { message })
    }
    fn identity(&self) -> SideIdentity {
        SideIdentity {
            tool: "test".into(),
            version: "1".into(),
            name: "target".into(),
            observations: vec!["result".into()],
        }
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
        // On the agent channel the hidden ones are not asked for.
        let known = crate::scenarios();
        let mut unasked = known.clone();
        unasked.retain(|known| {
            let is_it = |asked: &Scenario| asked.scenario_id == known.scenario_id;
            !scenarios.iter().any(is_it)
        });
        let is_unasked = |id: &str| unasked.iter().any(|s| s.scenario_id == id);
        let has_baseline = unasked.len() < known.len();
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
        out.observations
            .retain(|record| !is_unasked(&record.scenario_id));
        out.failures
            .retain(|failure| !is_unasked(&failure.scenario_id));
        let is_extra = |s: &&Scenario| known.iter().all(|k| k.scenario_id != s.scenario_id);
        for scenario in scenarios.iter().filter(is_extra) {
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
    default_policy: Rc<RefCell<Option<ToolPolicyDefaults>>>,
    default_compare: Rc<Cell<Option<CompareSettings>>>,
    original_prerequisites: Rc<RefCell<BTreeMap<String, PrerequisiteResult>>>,
    target_prerequisites: Rc<RefCell<Prerequisites>>,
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
        let default_policy = Rc::new(RefCell::new(None));
        let original_prerequisites = Rc::new(RefCell::new(BTreeMap::new()));
        let target_prerequisites = Rc::new(RefCell::new(Ok(BTreeMap::new())));
        let kernel = Kernel::new(
            Box::new(FakeOriginal {
                revision: original_revision.clone(),
                values: original.clone(),
                rejected: original_rejected.clone(),
                received: original_received.clone(),
                scenario_change: scenario_change.clone(),
                prerequisites: original_prerequisites.clone(),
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
                default_policy: default_policy.clone(),
                prerequisites: target_prerequisites.clone(),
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
            default_policy,
            original_prerequisites,
            target_prerequisites,
        };
        harness
            .kernel
            .init(InitRequest {
                manifest_name: Some("test".into()),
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

    fn agent_kernel(&self) -> Kernel {
        let mut kernel = Kernel::new(
            Box::new(FakeOriginal {
                revision: self.original_revision.clone(),
                values: self.original.clone(),
                rejected: self.original_rejected.clone(),
                received: self.original_received.clone(),
                scenario_change: self.scenario_change.clone(),
                prerequisites: self.original_prerequisites.clone(),
            }),
            Box::new(Target {
                default_policy: self.default_policy.clone(),
                prepare_fails: self.prepare_fails.clone(),
                prepare_calls: self.prepare_calls.clone(),
                revision: self.target_revision.clone(),
                values: self.target_values.clone(),
                extra_target: self.extra_target.clone(),
                target_reply: self.target_reply.clone(),
                run_calls: self.run_calls.clone(),
                checkers: self.checkers.clone(),
                checkers_error: self.checkers_error.clone(),
                check_requests: self.check_requests.clone(),
                run_check: self.run_check.clone(),
                default_compare: self.default_compare.clone(),
                prerequisites: self.target_prerequisites.clone(),
            }),
            Box::new(BuiltinComparator),
            Box::new(self.store.clone()),
            Box::new(|| AT.to_owned()),
        );
        kernel.restrict_to_agent();
        kernel
    }

    fn record(&mut self) -> RecordResponse {
        self.kernel.record(RecordRequest { units: None }).unwrap()
    }

    fn gate(&mut self) -> GateResponse {
        self.kernel.gate(request()).unwrap()
    }

    fn gate_again(&mut self) -> GateResponse {
        self.kernel
            .gate_with_options(
                UNIT.into(),
                GateOptions {
                    again: true,
                    ..GateOptions::default()
                },
            )
            .unwrap()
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
        self.target_revision.set(self.target_revision.get() + 1);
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

fn report_object(h: &Harness, gate: &GateEvent) -> serde_json::Value {
    let address = gate.report_digest.clone().unwrap();
    let text = h.store.0.borrow().objects[&address].clone();
    serde_json::from_str(&text).unwrap()
}

fn evidence_validator() -> jsonschema::Validator {
    let schema = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "urn:ata-protocol:schema:value:0",
            schema(include_str!("../../../../schemas/value.schema.json")),
        )
        .unwrap()
        .add(
            "urn:ata-protocol:schema:scenario:0",
            schema(include_str!("../../../../schemas/scenario.schema.json")),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&schema(include_str!(
            "../../../../schemas/evidence.schema.json"
        )))
        .unwrap()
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
