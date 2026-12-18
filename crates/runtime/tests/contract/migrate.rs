//! Migration loop driven by a scripted kernel API and agent invoker.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
};

use ata_runtime::{
    launcher::{AgentError, AgentInvoker, AgentOutcome, AgentTask, InvocationResult},
    migrate::Orchestrator,
};
use ata_types::{
    api::*,
    baseline::BaselineSet,
    compare::{CompareReport, Diff, DiffKind, Outcome, PointReport, Status},
    contract::Category,
    json::serde_json::json,
    scenario::{Observation, PointObservation, Scenario},
    sides::DiscoveredUnit,
    state::GateEvent,
};

#[derive(Default)]
struct Project {
    records: Vec<String>,
    file_lists: Vec<String>,
    gates: Vec<String>,
    targets: BTreeMap<String, i32>,
    invocations: Vec<String>,
}

struct MemoryKernel {
    project: Rc<RefCell<Project>>,
    units: Vec<String>,
    race_baseline: bool,
}

fn baseline(unit: &str) -> BaselineSet {
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": [1]}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let observation = PointObservation::new(
        scenario.scenario_id.clone(),
        "after-call".into(),
        Observation::from_json(&json!({"result": {"ok": 2}})).unwrap(),
    );
    BaselineSet {
        unit: unit.into(),
        source: Some("src".into()),
        revision: "r1".into(),
        required_commands: Default::default(),
        scenarios: vec![scenario],
        observations: vec![observation],
    }
}

impl KernelApi for MemoryKernel {
    fn init(&mut self, _: InitRequest) -> Result<InitResponse, ApiError> {
        panic!("the orchestrator does not initialize sessions")
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        Ok(DiscoverResponse {
            units: self
                .units
                .iter()
                .map(|id| DiscoveredUnit {
                    id: id.clone(),
                    source: "src".into(),
                })
                .collect(),
        })
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        let [unit]: [String; 1] = request.units.unwrap().try_into().unwrap();
        let mut project = self.project.borrow_mut();
        assert!(
            !project.records.contains(&unit),
            "must not replace a baseline"
        );
        project.records.push(unit.clone());
        let candidate = baseline(&unit).digest();
        if self.race_baseline {
            // A concurrent client recorded the unit first: this candidate is only staged.
            return Ok(RecordResponse {
                recorded: vec![],
                pending: vec![PendingUnit {
                    unit,
                    proposal: "p-1".into(),
                    candidate_digest: candidate,
                }],
            });
        }
        Ok(RecordResponse {
            recorded: vec![RecordedUnit {
                baseline_digest: candidate,
                unit,
            }],
            pending: vec![],
        })
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        if !self.project.borrow().records.contains(&request.unit) {
            return Err(ApiError {
                code: ErrorCode::NotRecorded,
                message: "no baseline".into(),
            });
        }
        Ok(baseline(&request.unit))
    }

    fn files(&mut self, request: UnitRequest) -> Result<FilesResponse, ApiError> {
        let mut project = self.project.borrow_mut();
        assert!(project.records.contains(&request.unit));
        project.file_lists.push(request.unit);
        Ok(FilesResponse {
            files: vec!["target.json".into()],
        })
    }

    fn compare(&mut self, request: UnitRequest) -> Result<CompareResponse, ApiError> {
        let actual = self.project.borrow().targets[&request.unit];
        let (status, differences) = if actual == 2 {
            (Status::Match, vec![])
        } else {
            (
                Status::Mismatch,
                vec![Diff {
                    path: "after-call:$.result.ok".into(),
                    kind: DiffKind::Value,
                    expected: Some("2".into()),
                    actual: Some(actual.to_string()),
                }],
            )
        };
        let set = baseline(&request.unit);
        Ok(CompareResponse {
            target_revision: actual.to_string(),
            baseline_digest: Some(set.digest()),
            contract_digest: None,
            comparison_in_force: ata_types::compare::ComparisonInForce::default(),
            errors_checked_by_kind_only: 0,
            comparison: CompareReport {
                arm_kind: "visible".into(),
                points: vec![PointReport {
                    scenario_id: set.scenarios[0].scenario_id.clone(),
                    point: "after-call".into(),
                    outcomes: vec![Outcome {
                        category: Category::Preserve,
                        rule_id: None,
                        path: None,
                        status,
                        expectation: None,
                        differences,
                    }],
                    baseline_kind: None,
                    baseline: None,
                    target: None,
                }],
                unexpected: vec![],
                failures: vec![],
                unapplied: vec![],
                warnings: vec![],
            },
        })
    }

    fn propose_contract(&mut self, _: ProposeContractRequest) -> Result<ProposeResponse, ApiError> {
        panic!("the orchestrator must leave proposals to the caller")
    }

    fn propose_policy(&mut self, _: ProposePolicyRequest) -> Result<ProposeResponse, ApiError> {
        panic!("the orchestrator must leave proposals to the caller")
    }

    fn proposal(&mut self, _: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        panic!("the orchestrator does not review decisions")
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        let mut project = self.project.borrow_mut();
        let actual = project.targets[&request.unit];
        let passed = actual == 2;
        project.gates.push(request.unit.clone());
        Ok(GateResponse {
            event: GateEvent {
                baseline_digest: Some(baseline(&request.unit).digest()),
                unit: request.unit,
                at: "2026-01-01T00:00:00Z".into(),
                passed,
                inputs_digest: ata_types::json::digest("memory kernel context"),
                contract_digest: None,
                policy_digest: None,
                original_revision: Some("r1".into()),
                target_revision: Some(actual.to_string()),
                plan_digest: Some(ata_types::json::digest("plan")),
                observations_digest: Some(ata_types::json::digest("observations")),
                report_digest: Some(ata_types::json::digest("report")),
                revealed_digest: None,
                counts: BTreeMap::new(),
                reasons: if passed {
                    vec![]
                } else {
                    vec!["unresolved mismatch".into()]
                },
            },
            source: "src".into(),
            tool: ToolProvenance {
                origin: ToolOrigin::Installed,
                reference: "test".into(),
                snapshotted: true,
                snapshot_digest: None,
                snapshot_replaced: false,
                replacement_count: 0,
            },
            comparison_in_force: ata_types::compare::ComparisonInForce::default(),
            errors_checked_by_kind_only: 0,
            outputs_matched: if passed { 1 } else { 0 },
            outputs_total: 1,
            outputs_not_run: 0,
            independence: ata_types::confidence::IndependenceSummary {
                verdict: ata_types::confidence::IndependenceVerdict::Unknown,
                evidence: Vec::new(),
            },
            mode: ata_types::policy::VerificationMode::Default,
            defaults: ata_types::policy::DefaultsProvenance::default(),
            comparison: None,
        })
    }

    fn status(&mut self, _: StatusRequest) -> Result<StatusResponse, ApiError> {
        Ok(StatusResponse {
            units: self
                .units
                .iter()
                .map(|unit| StatusEntry {
                    unit: unit.clone(),
                    source: "src".into(),
                    status: UnitStatus::Discovered,
                    reasons: Vec::new(),
                    unauthenticated_decisions: Vec::new(),
                    contract_digest: None,
                    policy_digest: None,
                })
                .collect(),
        })
    }

    fn confidence(
        &mut self,
        _: ata_types::confidence::ConfidenceRequest,
    ) -> Result<ata_types::confidence::ConfidenceResponse, ApiError> {
        Ok(ata_types::confidence::ConfidenceResponse { units: Vec::new() })
    }
}

struct ScriptedAgent {
    project: Rc<RefCell<Project>>,
    edits: VecDeque<i32>,
}

impl AgentInvoker for ScriptedAgent {
    fn invoke(&mut self, task: AgentTask) -> Result<AgentOutcome, AgentError> {
        let mut project = self.project.borrow_mut();
        assert!(project.file_lists.contains(&task.unit));
        let new_target = self.edits.pop_front().expect("unexpected agent attempt");
        project.targets.insert(task.unit.clone(), new_target);
        project.invocations.push(task.unit);
        Ok(AgentOutcome {
            result: InvocationResult::BadResult,
            instruction_digest: String::new(),
            stderr: vec![],
            stderr_truncated: false,
            stderr_dropped_bytes: 0,
        })
    }
}

fn rig(units: &[&str], edits: &[i32], race_baseline: bool) -> (Orchestrator, Rc<RefCell<Project>>) {
    let units = units.iter().map(|id| (*id).to_owned()).collect();
    let project = Rc::new(RefCell::new(Project::default()));
    let kernel = Box::new(MemoryKernel {
        project: Rc::clone(&project),
        units,
        race_baseline,
    });
    let agent = Box::new(ScriptedAgent {
        project: Rc::clone(&project),
        edits: edits.iter().copied().collect(),
    });
    (Orchestrator::new(kernel, agent, "migrated".into()), project)
}

#[test]
fn mismatch_retries_and_gate_is_authoritative_even_with_bad_result() {
    let (mut runner, project) = rig(&["inc"], &[3, 2], false);
    let report = runner.migrate_unit("inc".into(), 3).unwrap();
    assert!(report.gate.passed);
    assert_eq!(report.source, "src");
    assert_eq!(report.tool.reference, "test");
    assert_eq!(
        report.comparison_in_force,
        ata_types::compare::ComparisonInForce::default()
    );
    assert_eq!(report.errors_checked_by_kind_only, 0);
    assert_eq!(report.comparison.points[0].verdict(), Status::Match);
    let project = project.borrow();
    assert_eq!(project.gates, ["inc"]);
    assert_eq!(project.invocations, ["inc", "inc"]);
}

#[test]
fn exhaustion_gates_and_returns_latest_mismatch_without_deciding() {
    let (mut runner, project) = rig(&["inc"], &[4, 5], true);
    let report = runner.migrate_unit("inc".into(), 2).unwrap();
    assert!(!report.gate.passed);
    let point = &report.comparison.points[0];
    assert_eq!(point.verdict(), Status::Mismatch);
    assert_eq!(
        point.outcomes[0].differences[0].actual.as_deref(),
        Some("5")
    );
    assert_eq!(report.attempts.len(), 2);
    assert_eq!(project.borrow().gates, ["inc"]);
}

#[test]
fn all_units_run_in_discovery_order() {
    let (mut runner, project) = rig(&["z", "a"], &[3, 2], false);
    let reports = runner.migrate_all(1).unwrap();
    assert!(!reports[0].gate.passed);
    assert!(reports[1].gate.passed);
    assert_eq!(project.borrow().gates, ["z", "a"]);
}
