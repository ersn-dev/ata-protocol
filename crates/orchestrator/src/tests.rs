use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    time::Duration,
};

use ata_types::{
    api::*,
    compare::{Diff, DiffKind, Outcome, PointReport, Status},
    contract::Category,
    json::serde_json::json,
    scenario::{ExecutionReply, Observation, PointObservation, Scenario},
};

use super::*;

#[derive(Default)]
struct Repo {
    records: Vec<String>,
    scaffolds: Vec<String>,
    gates: Vec<String>,
    ports: BTreeMap<String, i32>,
    tasks: Vec<AgentTask>,
}

struct MemoryKernel {
    repo: Rc<RefCell<Repo>>,
    units: Vec<String>,
    race_baseline: bool,
}

fn baseline(unit: &str) -> BaselineSet {
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": [1]}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let observation = PointObservation {
        scenario_id: scenario.scenario_id.clone(),
        point: "after-call".into(),
        observation: Observation::from_json(&json!({"result": {"ok": 2}})).unwrap(),
    };
    BaselineSet::build(
        unit.into(),
        "r1".into(),
        vec![scenario],
        ExecutionReply {
            observations: vec![observation],
            failures: vec![],
        },
    )
    .unwrap()
}

impl KernelApi for MemoryKernel {
    fn init(&mut self, _: InitRequest) -> Result<InitResponse, ApiError> {
        panic!("the orchestrator does not initialize sessions")
    }

    fn discover(&mut self) -> Result<DiscoverResponse, ApiError> {
        Ok(DiscoverResponse {
            units: self.units.clone(),
        })
    }

    fn record(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        let [unit]: [String; 1] = request.units.unwrap().try_into().unwrap();
        let mut repo = self.repo.borrow_mut();
        assert!(!repo.records.contains(&unit), "must not replace a baseline");
        repo.records.push(unit.clone());
        let candidate = baseline(&unit).digest();
        if self.race_baseline {
            // A concurrent client recorded the unit first: this candidate is only staged.
            return Ok(RecordResponse {
                recorded: vec![],
                pending: vec![PendingUnit {
                    unit,
                    proposal: "d-1".into(),
                    candidate,
                }],
            });
        }
        Ok(RecordResponse {
            recorded: vec![RecordedUnit {
                baseline: candidate,
                unit,
            }],
            pending: vec![],
        })
    }

    fn baseline(&mut self, request: UnitRequest) -> Result<BaselineSet, ApiError> {
        if !self.repo.borrow().records.contains(&request.unit) {
            return Err(ApiError {
                code: ErrorCode::NotRecorded,
                message: "no baseline".into(),
            });
        }
        Ok(baseline(&request.unit))
    }

    fn scaffold(&mut self, request: UnitRequest) -> Result<ScaffoldResponse, ApiError> {
        let mut repo = self.repo.borrow_mut();
        assert!(repo.records.contains(&request.unit));
        repo.scaffolds.push(request.unit);
        Ok(ScaffoldResponse {
            files: vec!["port.json".into()],
        })
    }

    fn verify(&mut self, request: UnitRequest) -> Result<VerifyResponse, ApiError> {
        let actual = self.repo.borrow().ports[&request.unit];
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
        Ok(VerifyResponse {
            target_revision: actual.to_string(),
            baseline: set.digest(),
            contract: None,
            report: CompareReport {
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
                    baseline: None,
                    port: None,
                }],
                unexpected: vec![],
                failures: vec![],
                unapplied: vec![],
                warnings: vec![],
            },
        })
    }

    fn propose(&mut self, _: ProposeRequest) -> Result<ProposeResponse, ApiError> {
        panic!("the orchestrator must leave proposals to the caller")
    }

    fn proposal(&mut self, _: ProposalRequest) -> Result<ProposalResponse, ApiError> {
        panic!("the orchestrator does not review decisions")
    }

    fn decide(&mut self, _: DecideRequest) -> Result<DecideResponse, ApiError> {
        panic!("the orchestrator must never decide")
    }

    fn recover(&mut self) -> Result<RecoverResponse, ApiError> {
        panic!("the orchestrator must never recover")
    }

    fn gate(&mut self, request: UnitRequest) -> Result<GateResponse, ApiError> {
        let mut repo = self.repo.borrow_mut();
        let actual = repo.ports[&request.unit];
        let passed = actual == 2;
        repo.gates.push(request.unit.clone());
        Ok(GateResponse {
            event: GateEvent {
                baseline: Some(baseline(&request.unit).digest()),
                unit: request.unit,
                at: "2026-01-01T00:00:00Z".into(),
                passed,
                context: ata_types::json::digest("memory kernel context"),
                contract: None,
                source_revision: Some("r1".into()),
                target_revision: Some(actual.to_string()),
                plan: Some(ata_types::json::digest("plan")),
                observations: Some(ata_types::json::digest("observations")),
                report: Some(ata_types::json::digest("report")),
                counts: BTreeMap::new(),
                reasons: if passed {
                    vec![]
                } else {
                    vec!["unresolved mismatch".into()]
                },
            },
            report: None,
        })
    }

    fn status(&mut self, _: StatusRequest) -> Result<StatusResponse, ApiError> {
        panic!("gate gives the final adjudication")
    }
}

struct ScriptedAgent {
    repo: Rc<RefCell<Repo>>,
    edits: VecDeque<i32>,
}

impl AgentInvoker for ScriptedAgent {
    fn invoke(&mut self, task: AgentTask) -> Result<AgentOutcome, AgentError> {
        let mut repo = self.repo.borrow_mut();
        assert!(repo.scaffolds.contains(&task.unit));
        let new_port = self.edits.pop_front().expect("unexpected agent attempt");
        repo.ports.insert(task.unit.clone(), new_port);
        repo.tasks.push(task);
        Ok(AgentOutcome {
            stdout: vec![],
            stderr: vec![],
            exit_code: Some(0),
            timed_out: false,
        })
    }
}

fn rig(units: &[&str], edits: &[i32], race_baseline: bool) -> (Orchestrator, Rc<RefCell<Repo>>) {
    let units = units.iter().map(|id| (*id).to_owned()).collect();
    let repo = Rc::new(RefCell::new(Repo::default()));
    let kernel = Box::new(MemoryKernel {
        repo: Rc::clone(&repo),
        units,
        race_baseline,
    });
    let agent = Box::new(ScriptedAgent {
        repo: Rc::clone(&repo),
        edits: edits.iter().copied().collect(),
    });
    let workspace = std::env::current_dir().unwrap().join("port");
    (Orchestrator::new(kernel, agent, workspace), repo)
}

#[test]
fn mismatch_is_sent_back_before_retry_and_gate() {
    let (mut runner, repo) = rig(&["inc"], &[3, 2], false);
    let report = runner.port_unit("inc".into(), 3).unwrap();
    assert!(report.gate.passed);
    assert_eq!(report.comparison.points[0].verdict(), Status::Match);
    let repo = repo.borrow();
    assert_eq!(repo.gates, ["inc"]);
    let [initial, retry] = repo.tasks.as_slice() else {
        panic!("expected one retry")
    };
    assert!(initial.previous_comparison.is_none());
    assert!(initial.workspace.ends_with("port"));
    assert_eq!(initial.unit, "inc");
    assert_eq!(initial.baseline[0].observation.to_json()["result"]["ok"], 2);
    let first = &retry.previous_comparison.as_ref().unwrap().points[0];
    assert_eq!(first.scenario_id, retry.scenarios[0].scenario_id);
    assert_eq!(
        first.outcomes[0].differences[0].actual.as_deref(),
        Some("3")
    );
    assert!(
        retry
            .prompt()
            .contains("after-call:$.result.ok (value): expected 2, actual 3")
    );
}

#[test]
fn exhaustion_gates_and_returns_latest_mismatch_without_deciding() {
    let (mut runner, repo) = rig(&["inc"], &[4, 5], true);
    let report = runner.port_unit("inc".into(), 2).unwrap();
    assert!(!report.gate.passed);
    let point = &report.comparison.points[0];
    assert_eq!(point.verdict(), Status::Mismatch);
    assert_eq!(
        point.outcomes[0].differences[0].actual.as_deref(),
        Some("5")
    );
    assert_eq!(report.attempts.len(), 2);
    assert_eq!(repo.borrow().gates, ["inc"]);
}

#[test]
fn all_units_run_in_discovery_order() {
    let (mut runner, repo) = rig(&["z", "a"], &[3, 2], false);
    let reports = runner.port_all(1).unwrap();
    assert!(!reports[0].gate.passed);
    assert!(reports[1].gate.passed);
    assert_eq!(repo.borrow().gates, ["z", "a"]);
}

#[cfg(unix)]
fn command_fixture(prompt_extension: &str) -> AgentTask {
    AgentTask {
        unit: "inc".into(),
        workspace: std::env::current_dir().unwrap().join("port"),
        scenarios: vec![
            Scenario::from_body(json!({
                "steps": [{"action": "call", "input": prompt_extension}],
                "points": {"after-call": {"after_step": 0, "components": ["result"]}}
            }))
            .unwrap(),
        ],
        baseline: baseline("inc").observations,
        previous_comparison: None,
    }
}

#[cfg(unix)]
#[test]
fn command_agent_sends_prompt_and_captures_binary_streams_and_exit_status() {
    let root = std::env::current_dir().unwrap();
    let mut agent = CommandAgent::new(
        root.clone(),
        [
            "sh",
            "-c",
            r#"printf '\000%s' "$1" >&2; pwd; cat; exit 7"#,
            "agent",
            "first arg; not shell code",
        ]
        .map(Into::into)
        .to_vec(),
        Duration::from_secs(2),
    );
    let task = command_fixture(&"x".repeat(128 * 1024));
    let prompt = task.prompt();
    let outcome = agent.invoke(task).unwrap();
    assert_eq!(outcome.exit_code, Some(7));
    assert!(!outcome.timed_out);
    assert_eq!(outcome.stderr, b"\0first arg; not shell code");
    let stdout = String::from_utf8(outcome.stdout).unwrap();
    let (cwd, payload) = stdout.split_once('\n').unwrap();
    assert_eq!(PathBuf::from(cwd), root);
    assert_eq!(payload, prompt);
}

#[cfg(unix)]
#[test]
fn command_agent_times_out_even_when_stdin_is_blocked() {
    let mut agent = CommandAgent::new(
        std::env::current_dir().unwrap(),
        ["sleep", "5"].map(Into::into).to_vec(),
        Duration::from_millis(100),
    );
    let outcome = agent
        .invoke(command_fixture(&"x".repeat(128 * 1024)))
        .unwrap();
    assert!(outcome.timed_out);
    assert_eq!(outcome.exit_code, None);
}
