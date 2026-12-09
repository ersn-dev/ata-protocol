use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
};

use ata_types::{
    api::*,
    baseline::BaselineSet,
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
    invocations: Vec<String>,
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
    let observation = PointObservation::new(
        scenario.scenario_id.clone(),
        "after-call".into(),
        Observation::from_json(&json!({"result": {"ok": 2}})).unwrap(),
    );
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
            baseline: Some(set.digest()),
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
        repo.invocations.push(task.unit);
        Ok(AgentOutcome {
            result: InvocationResult::BadResult,
            instruction_digest: String::new(),
            stderr: vec![],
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
    (Orchestrator::new(kernel, agent, "port".into()), repo)
}

#[test]
fn mismatch_retries_and_gate_is_authoritative_even_with_bad_result() {
    let (mut runner, repo) = rig(&["inc"], &[3, 2], false);
    let report = runner.port_unit("inc".into(), 3).unwrap();
    assert!(report.gate.passed);
    assert_eq!(report.comparison.points[0].verdict(), Status::Match);
    let repo = repo.borrow();
    assert_eq!(repo.gates, ["inc"]);
    assert_eq!(repo.invocations, ["inc", "inc"]);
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
fn launcher(root: &std::path::Path, script: &str, arg: &str) -> AgentOutcome {
    let mcp = McpLaunch {
        command: vec!["/fixture/ata-mcp".into(), "--stdio".into()],
        env: BTreeMap::from([(
            "ATA_CONTEXT_DELIVERY_LOG".into(),
            "/fixture/delivery".into(),
        )]),
    };
    CommandAgent::new(
        root.into(),
        ["sh", "-c", script, "launcher", arg]
            .map(Into::into)
            .to_vec(),
        std::num::NonZeroU32::MIN,
        mcp,
    )
    .invoke(AgentTask {
        unit: "inc".into(),
        workspace: "relative port".into(),
    })
    .unwrap()
}

#[cfg(unix)]
#[test]
fn launcher_gets_one_canonical_request_and_failed_reply_is_valid() {
    let root = tempfile::tempdir().unwrap();
    let outcome = launcher(
        root.path(),
        r#"cat > request.json; printf '%s' "$1""#,
        r#"{"format":"ata.agent-invoke-result/0","outcome":"failed","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#,
    );
    let instruction = "Call the ata_context tool for unit inc before anything else, then do the work it describes in the target workspace. Do not edit .ata/.";
    let expected = concat!(
        r#"{"deadline_s":1,"format":"ata.agent-invoke/0","instruction":""#,
        "Call the ata_context tool for unit inc before anything else, then do the work it describes in the target workspace. Do not edit .ata/.",
        r#"","mcp":{"command":["/fixture/ata-mcp","--stdio"],"cwd":".","env":{"ATA_CONTEXT_DELIVERY_LOG":"/fixture/delivery"}},"unit":"inc","workspace":"relative port"}"#,
    );
    assert_eq!(
        std::fs::read(root.path().join("request.json")).unwrap(),
        expected.as_bytes()
    );
    assert_eq!(
        outcome.instruction_digest,
        ata_types::json::digest(instruction)
    );
    let InvocationResult::Failed(provenance) = outcome.result else {
        panic!(
            "expected the launcher's failure reply, got {:?}",
            outcome.result
        );
    };
    assert_eq!(provenance.transcript, "tr.log");
    assert_eq!(provenance.agent.cli_version, "1");
}

#[cfg(unix)]
#[test]
fn malformed_launcher_result_differs_from_nonzero_exit() {
    let root = tempfile::tempdir().unwrap();
    let valid = r#"{"format":"ata.agent-invoke-result/0","outcome":"finished","agent":{"cli":"fixture","cli_version":"1","model":"test"},"transcript":"tr.log"}"#;
    for invalid in [
        "".into(),
        format!("{valid}{valid}"),
        valid.replace("result/0", "result/1"),
        valid.replace(r#""model":"test""#, r#""model":"first","model":"test""#),
        valid.replace("tr.log", ""),
    ] {
        let outcome = launcher(root.path(), r#"printf '%s' "$1""#, &invalid);
        assert!(
            matches!(outcome.result, InvocationResult::BadResult),
            "{invalid:?}"
        );
    }
    let outcome = launcher(
        root.path(),
        r#"printf '%s' "$1"; printf '\000exit' >&2; exit 7"#,
        valid,
    );
    assert!(matches!(outcome.result, InvocationResult::Exit(Some(7))));
    assert_eq!(outcome.stderr, b"\0exit");
}

#[cfg(target_os = "linux")]
#[test]
fn launcher_timeout_kills_group_when_exited_leader_left_a_descendant() {
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    let root = tempfile::tempdir().unwrap();
    let outcome = launcher(
        root.path(),
        r#"sleep 5 & printf '%s %s\n' "$$" "$!" > pids; exit 7"#,
        "",
    );
    let pids = fs::read_to_string(root.path().join("pids")).unwrap();
    let (leader, descendant) = pids.trim().split_once(' ').unwrap();
    let descendant_alive = || match fs::read_to_string(format!("/proc/{descendant}/stat")) {
        Ok(stat) => !matches!(stat.rsplit_once(") ").unwrap().1.as_bytes()[0], b'Z' | b'X'),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => panic!("cannot inspect descendant: {err}"),
    };
    let until = Instant::now() + Duration::from_millis(150);
    while descendant_alive() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !descendant_alive(),
        "timeout left descendant {descendant} alive"
    );
    assert!(
        !std::path::Path::new(&format!("/proc/{leader}")).exists(),
        "launcher was not reaped"
    );
    assert!(matches!(outcome.result, InvocationResult::Timeout));
}
