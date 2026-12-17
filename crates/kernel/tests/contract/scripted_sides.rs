//! Scripted original and target sides driven by the shared test harness.

use ata_types::contract::CompareSettings;
use ata_types::json::serde_json::json;
use ata_types::scenario::{ExecutionReply, Failure, Observation, PointObservation, Scenario};
use ata_types::sides::{
    CheckerRequest, ComponentIdentity, EvidenceItem, OriginalSide, Recording, SideError,
    SideIdentity, TargetSide,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

pub(crate) const UNIT: &str = "drafts";
pub(crate) const AT: &str = "2026-12-04T12:00:00Z";

pub(crate) type Values = BTreeMap<String, (i64, String)>;

pub(crate) fn scenarios() -> Vec<Scenario> {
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

pub(crate) fn multi_id() -> String {
    scenarios()[0].scenario_id.clone()
}

pub(crate) fn original_values() -> Values {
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
pub(crate) fn observation(status: i64, id: &str) -> Observation {
    if status < 0 {
        return Observation::from_json(
            &json!({"result": {"error": {"kind": "error", "message": id}}}),
        )
        .unwrap();
    }
    Observation::from_json(&json!({"result": {"ok": {"$map": [["status", status], ["id", id]]}}}))
        .unwrap()
}

pub(crate) fn reply(values: &Values, drop: Option<&str>) -> ExecutionReply {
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

pub(crate) struct FakeOriginal {
    pub(crate) revision: Rc<Cell<u8>>,
    pub(crate) values: Rc<RefCell<Values>>,
    pub(crate) rejected: Rc<RefCell<Option<Observation>>>,
    pub(crate) received: Rc<RefCell<Option<PointObservation>>>,
    pub(crate) scenario_change: Rc<Cell<ScenarioChange>>,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum ScenarioChange {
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
pub(crate) enum TargetReply {
    #[default]
    Values,
    Drop(&'static str),
    Duplicate,
    Observation(&'static str, Observation),
    WireRecord(PointObservation),
    Fail,
    Crash,
}

pub(crate) type CheckResponder = Box<dyn FnMut(&CheckerRequest) -> Result<EvidenceItem, SideError>>;

pub(crate) struct Target {
    pub(crate) prepare_fails: Rc<Cell<bool>>,
    pub(crate) prepare_calls: Rc<Cell<usize>>,
    pub(crate) revision: Rc<Cell<u8>>,
    pub(crate) values: Rc<RefCell<Values>>,
    pub(crate) extra_target: Rc<RefCell<BTreeMap<(String, String), Observation>>>,
    pub(crate) target_reply: Rc<RefCell<TargetReply>>,
    pub(crate) run_calls: Rc<RefCell<Vec<Vec<String>>>>,
    pub(crate) checkers: Rc<RefCell<Vec<ComponentIdentity>>>,
    pub(crate) checkers_error: Rc<RefCell<Option<String>>>,
    pub(crate) check_requests: Rc<RefCell<Vec<CheckerRequest>>>,
    pub(crate) run_check: Rc<RefCell<Option<CheckResponder>>>,
    pub(crate) default_compare: Rc<Cell<Option<CompareSettings>>>,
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
