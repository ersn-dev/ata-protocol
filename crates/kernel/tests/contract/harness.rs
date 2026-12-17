//! Kernel harness wiring the scripted sides to an in-memory store, plus report helpers.

use ata_compare::BuiltinComparator;
use ata_kernel::Kernel;
use ata_testkit::memory_store::MemoryStore;
use ata_types::api::*;
use ata_types::contract::CompareSettings;
use ata_types::json::serde_json;
use ata_types::json::serde_json::json;
use ata_types::scenario::{Observation, PointObservation};
use ata_types::sides::{CheckerRequest, ComponentIdentity};
use ata_types::state::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::scripted_sides::*;

pub(crate) struct Harness {
    pub(crate) kernel: Kernel,
    pub(crate) store: MemoryStore,
    pub(crate) original: Rc<RefCell<Values>>,
    pub(crate) original_rejected: Rc<RefCell<Option<Observation>>>,
    pub(crate) target_values: Rc<RefCell<Values>>,
    pub(crate) extra_target: Rc<RefCell<BTreeMap<(String, String), Observation>>>,
    pub(crate) target_reply: Rc<RefCell<TargetReply>>,
    pub(crate) original_revision: Rc<Cell<u8>>,
    pub(crate) target_revision: Rc<Cell<u8>>,
    pub(crate) prepare_fails: Rc<Cell<bool>>,
    pub(crate) prepare_calls: Rc<Cell<usize>>,
    pub(crate) run_calls: Rc<RefCell<Vec<Vec<String>>>>,
    pub(crate) checkers: Rc<RefCell<Vec<ComponentIdentity>>>,
    pub(crate) checkers_error: Rc<RefCell<Option<String>>>,
    pub(crate) check_requests: Rc<RefCell<Vec<CheckerRequest>>>,
    pub(crate) run_check: Rc<RefCell<Option<CheckResponder>>>,
    pub(crate) original_received: Rc<RefCell<Option<PointObservation>>>,
    pub(crate) scenario_change: Rc<Cell<ScenarioChange>>,
    pub(crate) default_compare: Rc<Cell<Option<CompareSettings>>>,
}

impl Harness {
    pub(crate) fn new() -> Self {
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

    pub(crate) fn record(&mut self) -> RecordResponse {
        self.kernel.record(RecordRequest { units: None }).unwrap()
    }

    pub(crate) fn gate(&mut self) -> GateResponse {
        self.kernel.gate(request()).unwrap()
    }

    pub(crate) fn status(&mut self) -> StatusEntry {
        self.kernel
            .status(StatusRequest { unit: None })
            .unwrap()
            .units
            .remove(0)
    }

    pub(crate) fn agent_status(&mut self) -> AgentUnitState {
        self.kernel
            .agent_status(StatusRequest {
                unit: Some(UNIT.into()),
            })
            .unwrap()
            .remove(0)
    }

    pub(crate) fn approve(&mut self, proposal: &str) {
        self.decide(proposal, true);
    }

    pub(crate) fn decide(&mut self, proposal: &str, approve: bool) {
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

    pub(crate) fn propose_contract(&mut self, contract: &str) -> Result<String, ApiError> {
        self.kernel
            .propose_contract(ProposeContractRequest {
                unit: UNIT.into(),
                contract: contract.into(),
                reason: "test".into(),
            })
            .map(|response| response.proposal.id)
    }

    pub(crate) fn propose_policy(&mut self, policy: &str) -> Result<String, ApiError> {
        self.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy.into(),
                reason: "test policy".into(),
            })
            .map(|response| response.proposal.id)
    }

    pub(crate) fn private_bundle(&self, gate: &GateEvent) -> serde_json::Value {
        let report_digest = gate.report_digest.as_deref().unwrap();
        let key = format!("gate-{}", &report_digest[7..]);
        let raw = self.store.0.borrow().private.get(&key).unwrap().clone();
        serde_json::from_str(&raw).unwrap()
    }

    pub(crate) fn set_target(&mut self, point: &str, status: i64, id: &str) {
        self.target_values
            .borrow_mut()
            .insert(point.into(), (status, id.into()));
    }
}

pub(crate) fn request() -> UnitRequest {
    UnitRequest { unit: UNIT.into() }
}

pub(crate) fn contract(revision: u64, rules: serde_json::Value) -> String {
    json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": revision,
        "compare": {"key_order": true, "messages": false},
        "rules": rules,
    })
    .to_string()
}

pub(crate) fn status_rules(expected_status: i64) -> serde_json::Value {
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

pub(crate) fn statuses(
    report: &ata_types::compare::CompareReport,
    point: &str,
) -> Vec<&'static str> {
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

pub(crate) fn report_object(h: &Harness, gate: &GateEvent) -> serde_json::Value {
    let address = gate.report_digest.clone().unwrap();
    let text = h.store.0.borrow().objects[&address].clone();
    serde_json::from_str(&text).unwrap()
}

pub(crate) fn evidence_validator() -> jsonschema::Validator {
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

pub(crate) fn ambiguous_status() -> Observation {
    Observation::from_json(&json!({
        "result": {"ok": {"$map": [
            ["status", 500],
            [{"$string": "status", "native": "char"}, 501],
            ["id", "req-2"]
        ]}}
    }))
    .unwrap()
}

pub(crate) fn set_ambiguous_status_target(h: &Harness) {
    *h.target_reply.borrow_mut() = TargetReply::Observation("rejected", ambiguous_status());
}

pub(crate) fn policy_doc(revision: u64, hidden: u64, checks: serde_json::Value) -> String {
    json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": UNIT,
        "revision": revision,
        "hidden_count": hidden,
        "checks": checks,
    })
    .to_string()
}
