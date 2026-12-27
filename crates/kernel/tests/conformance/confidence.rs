//! Unit and integration tests for deterministic confidence (`v1`) and independence reporting
//! (Issue #80 Part 2, verification spec §6.5 and §6.6).

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_kernel::confidence::{
    CheckerEvalInput, ComparisonEvalInput, ConfidenceEvalInput, evaluate_confidence_v1,
    evaluate_independence_verdict, outputs_agreement,
};
use ata_types::api::*;
use ata_types::compare::ComparisonSource;
use ata_types::confidence::{
    CONFIDENCE_VERSION, ConfidenceLevel, ConfidenceRequest, IndependenceVerdict,
    is_no_original_invocation_kind,
};
use ata_types::json::serde_json::json;
use ata_types::policy::POLICY_SCHEMA;
use ata_types::scenario::{ExecutionReply, PointObservation, Scenario};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::{
    CheckerRequest, ComponentIdentity, DiscoveredUnit, EvidenceItem, EvidenceStatus, MadeBatch,
    MakeBatch, OriginalSide, SealedInputs, SideError, SideIdentity, TargetSide,
};
use ata_types::state::*;

const UNIT: &str = "calc";
const AT: &str = "2026-12-16T00:00:00Z";
const KEY: [u8; 32] = [77; 32];

fn base_eval_input() -> ConfidenceEvalInput {
    ConfidenceEvalInput {
        gate_passed: Some(true),
        stale: false,
        sealed_status: "pass".into(),
        execution_isolation: ExecutionIsolation {
            method: IsolationMethod::Separate,
            original_absent_checked: true,
        },
        original_present_paths: Vec::new(),
        copy_scan_status: "pass".into(),
        checkers: Vec::new(),
        comparison: ComparisonEvalInput {
            key_order: true,
            messages: true,
            error_native: true,
            has_contract_relaxations: false,
        },
        tool_snapshotted: true,
        accepted_under_mode: false,
    }
}

#[test]
fn conformance_vectors_v1() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/confidence/cases.json");
    let raw = std::fs::read_to_string(&path).expect("read confidence conformance vectors");
    let doc: ata_types::json::serde_json::Value =
        ata_types::json::serde_json::from_str(&raw).expect("parse confidence conformance vectors");
    assert_eq!(doc["version"].as_str(), Some(CONFIDENCE_VERSION));
    let cases = doc["cases"].as_array().expect("cases array");
    assert!(!cases.is_empty());

    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let input = &case["input"];
        let iso = &input["execution_isolation"];
        let method = match iso["method"].as_str().expect("method") {
            "separate" => IsolationMethod::Separate,
            "temp-dir" => IsolationMethod::TempDir,
            "none" => IsolationMethod::None,
            other => panic!("unexpected isolation method {other:?} in {name}"),
        };
        let eval_input = ConfidenceEvalInput {
            gate_passed: input["gate_passed"].as_bool(),
            stale: input["stale"].as_bool().expect("stale"),
            sealed_status: input["sealed_status"]
                .as_str()
                .expect("sealed_status")
                .into(),
            execution_isolation: ExecutionIsolation {
                method,
                original_absent_checked: iso["original_absent_checked"]
                    .as_bool()
                    .expect("original_absent_checked"),
            },
            original_present_paths: input["original_present_paths"]
                .as_array()
                .expect("original_present_paths")
                .iter()
                .map(|v| v.as_str().expect("path string").to_owned())
                .collect(),
            copy_scan_status: input["copy_scan_status"]
                .as_str()
                .expect("copy_scan_status")
                .into(),
            checkers: input["checkers"]
                .as_array()
                .expect("checkers")
                .iter()
                .map(|c| CheckerEvalInput {
                    kind: c["kind"].as_str().expect("checker kind").into(),
                    status: c["status"].as_str().expect("checker status").into(),
                })
                .collect(),
            comparison: ComparisonEvalInput {
                key_order: input["comparison"]["key_order"]
                    .as_bool()
                    .expect("key_order"),
                messages: input["comparison"]["messages"].as_bool().expect("messages"),
                error_native: input["comparison"]["error_native"]
                    .as_bool()
                    .expect("error_native"),
                has_contract_relaxations: input["comparison"]["has_contract_relaxations"]
                    .as_bool()
                    .expect("has_contract_relaxations"),
            },
            tool_snapshotted: input
                .get("tool_snapshotted")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            accepted_under_mode: input
                .get("accepted_under_mode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        };
        let expected_verdict = match case["expected"]["ran_independently"].as_str().unwrap() {
            "yes" => IndependenceVerdict::Yes,
            "no" => IndependenceVerdict::No,
            "unknown" => IndependenceVerdict::Unknown,
            other => panic!("unexpected verdict {other:?} in {name}"),
        };
        let expected_level = match case["expected"]["level"].as_str().unwrap() {
            "none" => ConfidenceLevel::None,
            "low" => ConfidenceLevel::Low,
            "medium" => ConfidenceLevel::Medium,
            "high" => ConfidenceLevel::High,
            other => panic!("unexpected level {other:?} in {name}"),
        };
        let (verdict, level) = evaluate_confidence_v1(&eval_input);
        assert_eq!(
            verdict, expected_verdict,
            "case {name:?}: ran_independently mismatch"
        );
        assert_eq!(
            level, expected_level,
            "case {name:?}: confidence level mismatch"
        );
    }
}

#[test]
fn independence_verdict_rules_v1() {
    let iso_sep = ExecutionIsolation {
        method: IsolationMethod::Separate,
        original_absent_checked: true,
    };
    let iso_tmp = ExecutionIsolation {
        method: IsolationMethod::TempDir,
        original_absent_checked: true,
    };
    let iso_none = ExecutionIsolation {
        method: IsolationMethod::None,
        original_absent_checked: false,
    };

    // Yes: all three layers pass and no no-original-invocation checker failed.
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_sep, &[], "pass", &[], true),
        IndependenceVerdict::Yes
    );
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_tmp, &[], "pass", &[], true),
        IndependenceVerdict::Yes
    );
    assert_eq!(
        evaluate_independence_verdict(
            "pass",
            &iso_sep,
            &[],
            "pass",
            &[CheckerEvalInput {
                kind: "x-no-original-invocation".into(),
                status: "pass".into(),
            }],
            true,
        ),
        IndependenceVerdict::Yes
    );

    // No: each individual failure mode (even when tool is unpinned).
    assert_eq!(
        evaluate_independence_verdict("fail", &iso_sep, &[], "pass", &[], true),
        IndependenceVerdict::No
    );
    assert_eq!(
        evaluate_independence_verdict("fail", &iso_sep, &[], "pass", &[], false),
        IndependenceVerdict::No
    );
    assert_eq!(
        evaluate_independence_verdict(
            "pass",
            &iso_sep,
            &["orig/calc.py".into()],
            "pass",
            &[],
            true,
        ),
        IndependenceVerdict::No
    );
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_sep, &[], "fail", &[], true),
        IndependenceVerdict::No
    );
    assert_eq!(
        evaluate_independence_verdict(
            "pass",
            &iso_sep,
            &[],
            "pass",
            &[CheckerEvalInput {
                kind: "no-original-invocation".into(),
                status: "fail".into(),
            }],
            true,
        ),
        IndependenceVerdict::No
    );
    assert_eq!(
        evaluate_independence_verdict(
            "pass",
            &iso_sep,
            &[],
            "pass",
            &[CheckerEvalInput {
                kind: "x-no-original-invocation".into(),
                status: "fail".into(),
            }],
            true,
        ),
        IndependenceVerdict::No
    );

    // Unknown: missing/not-applicable/unavailable/not-run layer or unpinned tool without any failure.
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_sep, &[], "pass", &[], false),
        IndependenceVerdict::Unknown
    );
    assert_eq!(
        evaluate_independence_verdict("unavailable", &iso_sep, &[], "pass", &[], true),
        IndependenceVerdict::Unknown
    );
    assert_eq!(
        evaluate_independence_verdict("not-run", &iso_tmp, &[], "pass", &[], true),
        IndependenceVerdict::Unknown
    );
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_none, &[], "pass", &[], true),
        IndependenceVerdict::Unknown
    );
    assert_eq!(
        evaluate_independence_verdict(
            "pass",
            &ExecutionIsolation {
                method: IsolationMethod::TempDir,
                original_absent_checked: false,
            },
            &[],
            "pass",
            &[],
            true,
        ),
        IndependenceVerdict::Unknown
    );
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_sep, &[], "not-applicable", &[], true),
        IndependenceVerdict::Unknown
    );
    assert_eq!(
        evaluate_independence_verdict("pass", &iso_sep, &[], "not-run", &[], true),
        IndependenceVerdict::Unknown
    );
}

#[test]
fn confidence_level_rules_v1() {
    // High
    let high = base_eval_input();
    assert_eq!(
        evaluate_confidence_v1(&high),
        (IndependenceVerdict::Yes, ConfidenceLevel::High)
    );

    // Medium: temp-dir
    let mut med_tmp = base_eval_input();
    med_tmp.execution_isolation.method = IsolationMethod::TempDir;
    assert_eq!(
        evaluate_confidence_v1(&med_tmp),
        (IndependenceVerdict::Yes, ConfidenceLevel::Medium)
    );

    // Medium: separate with relaxed comparison
    let mut med_relaxed = base_eval_input();
    med_relaxed.comparison.messages = false;
    assert_eq!(
        evaluate_confidence_v1(&med_relaxed),
        (IndependenceVerdict::Yes, ConfidenceLevel::Medium)
    );

    // Medium: separate with contract relaxations
    let mut med_contract = base_eval_input();
    med_contract.comparison.has_contract_relaxations = true;
    assert_eq!(
        evaluate_confidence_v1(&med_contract),
        (IndependenceVerdict::Yes, ConfidenceLevel::Medium)
    );

    // Medium: separate with a not-run checker
    let mut med_not_run = base_eval_input();
    med_not_run.checkers.push(CheckerEvalInput {
        kind: "x-lint".into(),
        status: "not-run".into(),
    });
    assert_eq!(
        evaluate_confidence_v1(&med_not_run),
        (IndependenceVerdict::Yes, ConfidenceLevel::Medium)
    );

    // Low: unknown independence, current passing gate, no failed checkers
    let mut low = base_eval_input();
    low.sealed_status = "unavailable".into();
    assert_eq!(
        evaluate_confidence_v1(&low),
        (IndependenceVerdict::Unknown, ConfidenceLevel::Low)
    );

    // None: no gate
    let mut none_no_gate = base_eval_input();
    none_no_gate.gate_passed = None;
    assert_eq!(
        evaluate_confidence_v1(&none_no_gate).1,
        ConfidenceLevel::None
    );

    // None: failed gate
    let mut none_failed = base_eval_input();
    none_failed.gate_passed = Some(false);
    assert_eq!(
        evaluate_confidence_v1(&none_failed).1,
        ConfidenceLevel::None
    );

    // None: stale gate
    let mut none_stale = base_eval_input();
    none_stale.stale = true;
    assert_eq!(
        evaluate_confidence_v1(&none_stale),
        (IndependenceVerdict::Yes, ConfidenceLevel::None)
    );

    // None: unrelated checker failed
    let mut none_checker = base_eval_input();
    none_checker.checkers.push(CheckerEvalInput {
        kind: "x-lint".into(),
        status: "fail".into(),
    });
    assert_eq!(
        evaluate_confidence_v1(&none_checker),
        (IndependenceVerdict::Yes, ConfidenceLevel::None)
    );

    // None: independence failed
    let mut none_ind = base_eval_input();
    none_ind.copy_scan_status = "fail".into();
    assert_eq!(
        evaluate_confidence_v1(&none_ind),
        (IndependenceVerdict::No, ConfidenceLevel::None)
    );
}

#[test]
fn outputs_agreement_and_kind_helper() {
    let mut counts = BTreeMap::new();
    counts.insert("match".into(), 3);
    counts.insert("differs-as-allowed".into(), 1);
    counts.insert("meets-new-expectation".into(), 2);
    counts.insert("meets-requirement".into(), 1);
    counts.insert("excluded".into(), 5);
    counts.insert("mismatch".into(), 1);
    counts.insert("missing".into(), 1);
    counts.insert("not-run".into(), 2);
    assert_eq!(outputs_agreement(&counts), (7, 9, 2));

    let all_not_run = BTreeMap::from([("not-run".to_owned(), 1053)]);
    assert_eq!(outputs_agreement(&all_not_run), (0, 0, 1053));

    assert!(is_no_original_invocation_kind("no-original-invocation"));
    assert!(is_no_original_invocation_kind("x-no-original-invocation"));
    assert!(!is_no_original_invocation_kind("differential"));
    assert!(!is_no_original_invocation_kind("x-other"));
}

// --- End-to-end Kernel integration tests ---

#[derive(Default)]
struct StoreData {
    session: Option<Session>,
    objects: BTreeMap<String, String>,
    private: BTreeMap<String, String>,
    rng_counter: u64,
    log: Vec<LogEvent>,
    pin: Option<Head>,
    locked: bool,
}

#[derive(Clone, Default)]
struct MemoryStore(Rc<RefCell<StoreData>>);

struct Tx(MemoryStore);

impl Store for MemoryStore {
    fn peek_session(&self) -> Result<Option<Session>, ApiError> {
        Ok(self.0.borrow().session.clone())
    }

    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError> {
        let mut data = self.0.borrow_mut();
        if data.locked {
            return Err(ApiError {
                code: ErrorCode::Locked,
                message: "locked".into(),
            });
        }
        data.locked = true;
        Ok(Box::new(Tx(self.clone())))
    }
}

impl Drop for Tx {
    fn drop(&mut self) {
        self.0.0.borrow_mut().locked = false;
    }
}

impl StoreTransaction for Tx {
    fn session(&self) -> Result<Option<Session>, ApiError> {
        Ok(self.0.0.borrow().session.clone())
    }

    fn initialize(&mut self, config: SessionConfig) -> Result<Session, ApiError> {
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            project_id: "4".repeat(32),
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
        Ok(self.0.0.borrow().objects.get(&hash).cloned())
    }

    fn object_bytes(&self, hash: String) -> Result<Option<Vec<u8>>, ApiError> {
        Ok(self
            .0
            .0
            .borrow()
            .objects
            .get(&hash)
            .map(|s| s.as_bytes().to_vec()))
    }

    fn history(&mut self) -> Result<History, ApiError> {
        let data = self.0.0.borrow();
        let key = SigningKey::new(KEY);
        History::verify(data.log.clone(), Some(&key), data.pin.clone())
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
        for obj in objects {
            let text = String::from_utf8(obj.bytes).expect("utf8 object");
            data.objects.insert(obj.digest, text);
        }
        Ok(())
    }

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        self.store_objects(objects)?;
        let history = self.history()?;
        let mut data = self.0.0.borrow_mut();
        let line = LogEvent::new(event, history.head(), &SigningKey::new(KEY))?;
        data.pin = Some(line.head());
        data.log.push(line.clone());
        Ok(line)
    }

    fn get_private(&self, key: String) -> Result<Option<String>, ApiError> {
        Ok(self.0.0.borrow().private.get(&key).cloned())
    }

    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError> {
        self.0.0.borrow_mut().private.insert(key, content);
        Ok(())
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError> {
        let mut data = self.0.0.borrow_mut();
        data.rng_counter += 1;
        let bytes = data.rng_counter.to_le_bytes();
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            out.extend_from_slice(&bytes);
        }
        out.truncate(len);
        Ok(out)
    }
}

fn make_scenario(tag: &str, value: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["tag", tag], ["x", value]]}
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result"]
            }
        }
    }))
    .expect("valid scenario")
}

fn extract_tag_and_x(scenario: &Scenario) -> (&str, i64) {
    let entries = scenario
        .body
        .pointer("/steps/0/input/$map")
        .and_then(|v| v.as_array())
        .expect("map input");
    let tag = entries[0][1].as_str().unwrap_or("");
    let x = entries[1][1].as_i64().unwrap_or(0);
    (tag, x)
}

fn make_obs(scenario: &Scenario, val: i64) -> PointObservation {
    PointObservation::from_json(
        &json!({
            "schema": ata_types::scenario::SCHEMA,
            "scenario_id": scenario.scenario_id,
            "point": "after-call",
            "observation": {
                "result": { "ok": val }
            }
        }),
        true,
    )
    .expect("valid obs")
}

#[derive(Clone)]
struct FakeOriginal {
    scenarios: Vec<(Scenario, i64)>,
    revision: Rc<RefCell<String>>,
}

impl OriginalSide for FakeOriginal {
    fn identity_for(&self, source: &str) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: source.to_owned(),
            observations: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        Ok(vec![DiscoveredUnit {
            id: UNIT.into(),
            source: "python".into(),
        }])
    }

    fn revision(&mut self, _unit: String, _source: String) -> Result<String, SideError> {
        Ok(self.revision.borrow().clone())
    }

    fn pool(&mut self, _unit: String) -> Result<Vec<Scenario>, SideError> {
        Ok(self.scenarios.iter().map(|(s, _)| s.clone()).collect())
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        let observations = scenarios
            .iter()
            .map(|s| {
                let recorded = self
                    .scenarios
                    .iter()
                    .find(|(pooled, _)| pooled.scenario_id == s.scenario_id);
                make_obs(
                    s,
                    recorded.map_or_else(|| extract_tag_and_x(s).1 * 2, |(_, v)| *v),
                )
            })
            .collect();
        Ok((
            self.revision.borrow().clone(),
            ExecutionReply {
                observations,
                failures: Vec::new(),
            },
        ))
    }
}

struct PanicOriginal;

impl OriginalSide for PanicOriginal {
    fn identity_for(&self, source: &str) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: source.to_owned(),
            observations: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        panic!("original.discover must not be called in --env separate");
    }

    fn revision(&mut self, _unit: String, _source: String) -> Result<String, SideError> {
        panic!("original.revision must not be called in --env separate");
    }

    fn pool(&mut self, _unit: String) -> Result<Vec<Scenario>, SideError> {
        panic!("original.pool must not be called in --env separate");
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        _scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        panic!("original.run_scenarios must not be called in --env separate");
    }
}

#[derive(Clone)]
struct FakeTarget {
    revision: Rc<RefCell<String>>,
    fail_sealed: bool,
    checker_status: Option<EvidenceStatus>,
    checker_kind: String,
}

impl FakeTarget {
    fn new(revision: Rc<RefCell<String>>) -> Self {
        Self {
            revision,
            fail_sealed: false,
            checker_status: None,
            checker_kind: "x-no-original-invocation".into(),
        }
    }

    fn checker_identity(&self) -> ComponentIdentity {
        ComponentIdentity {
            name: "no-orig".into(),
            version: "1.0.0".into(),
            digest: format!("sha256:{}", "a".repeat(64)),
        }
    }
}

impl TargetSide for FakeTarget {
    fn identity(&self) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: "rust".into(),
            observations: Vec::new(),
        }
    }

    fn accepts_source(&self, source: &str) -> bool {
        source == "python"
    }

    fn revision(&mut self, _unit: String) -> Result<String, SideError> {
        Ok(self.revision.borrow().clone())
    }

    fn files(&mut self, _unit: String) -> Result<Vec<String>, SideError> {
        Ok(vec!["src/lib.rs".into()])
    }

    fn prepare(&mut self, _unit: String) -> Result<String, SideError> {
        Ok(self.revision.borrow().clone())
    }

    fn run(
        &mut self,
        _unit: String,
        _revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, SideError> {
        let observations = scenarios
            .iter()
            .map(|s| {
                let (tag, x) = extract_tag_and_x(s);
                let out = if self.fail_sealed && tag.starts_with("sealed") {
                    x * 2 + 1
                } else {
                    x * 2
                };
                make_obs(s, out)
            })
            .collect();
        Ok(ExecutionReply {
            observations,
            failures: Vec::new(),
        })
    }

    fn checkers(&self) -> Result<Vec<ComponentIdentity>, SideError> {
        if self.checker_status.is_some() {
            Ok(vec![self.checker_identity()])
        } else {
            Ok(Vec::new())
        }
    }

    fn run_check(
        &mut self,
        _unit: String,
        _revision: String,
        request: CheckerRequest,
    ) -> Result<EvidenceItem, SideError> {
        let status = self.checker_status.unwrap_or(EvidenceStatus::Pass);
        let scenarios_digest = ata_types::json::digest(
            ata_types::json::canonical_json(&json!(request.scenario_ids)).unwrap(),
        );
        let mut bound = BTreeMap::new();
        for key in &request.bound_keys {
            if let Some(val) = request.kernel_bound.get(key) {
                bound.insert(key.clone(), val.clone());
            }
        }
        Ok(EvidenceItem {
            schema: ata_kernel::EVIDENCE_SCHEMA.into(),
            check: Some(request.check),
            kind: self.checker_kind.clone(),
            claim: if status == EvidenceStatus::Pass {
                "target did not invoke original".into()
            } else {
                "target spawned original interpreter".into()
            },
            scenarios_digest,
            checker: self.checker_identity(),
            bound,
            status,
        })
    }
}

/// Scripted maker of sealed inputs: each request takes the next queued batch, and nothing can be
/// varied once the queue is empty.
#[derive(Clone, Default)]
struct Maker {
    answers: Rc<RefCell<VecDeque<Vec<SealedEntry>>>>,
    minimums: Rc<RefCell<Vec<u64>>>,
}

impl SealedInputs for Maker {
    fn make(&mut self, request: MakeBatch) -> Result<MadeBatch, SideError> {
        self.minimums.borrow_mut().push(request.minimum);
        Ok(MadeBatch {
            entries: self.answers.borrow_mut().pop_front().unwrap_or_default(),
            exhausted: true,
            ..MadeBatch::default()
        })
    }
}

fn setup_kernel(
    store: MemoryStore,
    orig_rev: Rc<RefCell<String>>,
    target_rev: Rc<RefCell<String>>,
    target: FakeTarget,
) -> (Kernel, Vec<Scenario>, Maker) {
    let maker = Maker::default();
    let s1 = make_scenario("base-1", 1);
    let s2 = make_scenario("base-2", 2);
    let s3 = make_scenario("base-3", 3);
    let original = FakeOriginal {
        scenarios: vec![(s1.clone(), 2), (s2.clone(), 4), (s3.clone(), 6)],
        revision: orig_rev,
    };
    let mut kernel = Kernel::new(
        Box::new(original),
        Box::new(target),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| AT.to_owned()),
    )
    .with_sealed_inputs(Box::new(maker.clone()));
    let snapshot_doc = ToolSnapshot {
        schema: TOOL_SNAPSHOT_SCHEMA.into(),
        manifest: ata_types::json::digest("{}"),
        files: Vec::new(),
    };
    let snap_text = snapshot_doc.to_canonical();
    let snap_digest = ata_types::json::digest(&snap_text);
    kernel
        .init(InitRequest {
            tool: Some("calc-tool".into()),
            manifest: None,
            source: Some("python".into()),
            target: "rust".into(),
            workspace: "target".into(),
            snapshot: true,
            initial_snapshot: Some(SnapshotCommit {
                snapshot_digest: snap_digest.clone(),
                objects: vec![StagedObject::text(snap_digest, snap_text)],
            }),
        })
        .unwrap();
    kernel.discover().unwrap();
    kernel.record(RecordRequest { units: None }).unwrap();
    let _ = target_rev;
    (kernel, vec![s1, s2, s3], maker)
}

/// Queue one batch per tag and input.
fn queue_batch(maker: &Maker, inputs: &[(&str, i64)]) -> Vec<Scenario> {
    let entries: Vec<SealedEntry> = inputs
        .iter()
        .map(|&(tag, x)| {
            let scenario = make_scenario(tag, x);
            SealedEntry {
                observations: vec![make_obs(&scenario, x * 2)],
                scenario,
                baseline_kind: BaselineKind::Reproduced,
            }
        })
        .collect();
    let scenarios = entries.iter().map(|e| e.scenario.clone()).collect();
    maker.answers.borrow_mut().push_back(entries);
    scenarios
}

#[test]
fn confidence_no_gate_and_unknown_unit() {
    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let (mut kernel, _, _) = setup_kernel(
        store,
        orig_rev,
        target_rev.clone(),
        FakeTarget::new(target_rev),
    );

    let err = kernel
        .confidence(ConfidenceRequest {
            unit: Some("missing".into()),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnknownUnit);

    let resp = kernel.confidence(ConfidenceRequest { unit: None }).unwrap();
    assert_eq!(resp.units.len(), 1);
    let summary = &resp.units[0];
    assert_eq!(summary.version, CONFIDENCE_VERSION);
    assert_eq!(summary.unit, UNIT);
    assert_eq!(summary.level, ConfidenceLevel::None);
    assert_eq!(summary.gate_passed, None);
    assert_eq!(summary.outputs_matched, 0);
    assert_eq!(summary.outputs_total, 0);
    assert_eq!(summary.ran_independently, IndependenceVerdict::Unknown);
    assert!(summary.independence_evidence.is_empty());
    assert!(summary.components.is_none());
}

#[test]
fn confidence_medium_temp_dir_and_staleness() {
    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let (mut kernel, _, maker) = setup_kernel(
        store,
        orig_rev,
        target_rev.clone(),
        FakeTarget::new(target_rev.clone()),
    );
    queue_batch(&maker, &[("sealed-1", 10)]);

    let gate = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(gate.event.passed);
    assert_eq!(gate.outputs_matched, 4);
    assert_eq!(gate.outputs_total, 4);
    assert_eq!(gate.independence.verdict, IndependenceVerdict::Yes);
    assert!(gate.independence.evidence.is_empty());

    let conf = kernel
        .confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    let s = &conf.units[0];
    assert_eq!(s.level, ConfidenceLevel::Medium);
    assert_eq!(s.gate_passed, Some(true));
    assert_eq!(s.outputs_matched, 4);
    assert_eq!(s.outputs_total, 4);
    assert_eq!(s.ran_independently, IndependenceVerdict::Yes);
    let comp = s.components.as_ref().unwrap();
    assert!(!comp.stale);
    assert!(comp.stale_reasons.is_empty());
    assert_eq!(comp.sealed.status, "pass");
    assert_eq!(comp.sealed.batch_size, 1);
    assert_eq!(comp.copy_scan.status, "pass");
    assert_eq!(comp.comparison.source, ComparisonSource::Default);
    assert!(!comp.comparison.has_contract_relaxations);

    // Mutate target revision -> stale -> ConfidenceLevel::None
    *target_rev.borrow_mut() = "tgt-2".into();
    let stale_conf = kernel
        .confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    let st = &stale_conf.units[0];
    assert_eq!(st.level, ConfidenceLevel::None);
    let st_comp = st.components.as_ref().unwrap();
    assert!(st_comp.stale);
    assert!(
        st_comp
            .stale_reasons
            .iter()
            .any(|r| r.contains("target revision changed"))
    );
}

#[test]
fn confidence_high_in_separate_env_without_original() {
    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let (mut kernel, _, maker) = setup_kernel(
        store.clone(),
        orig_rev,
        target_rev.clone(),
        FakeTarget::new(target_rev.clone()),
    );
    queue_batch(&maker, &[("sealed-1", 10)]);
    kernel.reproduce(UNIT.into(), None, None).unwrap();

    // Switch to a separate-env kernel with PanicOriginal.
    let mut sep_kernel = Kernel::new(
        Box::new(PanicOriginal),
        Box::new(FakeTarget::new(target_rev)),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| AT.to_owned()),
    );
    let gate = sep_kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Separate,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::Separate,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(gate.event.passed);
    assert_eq!(gate.independence.verdict, IndependenceVerdict::Yes);

    let conf = sep_kernel
        .confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    let s = &conf.units[0];
    assert_eq!(s.level, ConfidenceLevel::High);
    assert_eq!(s.ran_independently, IndependenceVerdict::Yes);
    assert!(!s.components.as_ref().unwrap().stale);
}

#[test]
fn independence_no_evidence_for_sealed_copy_scan_separate_and_checker() {
    // 1. Sealed scenario failure names the failing scenario_id
    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let mut target = FakeTarget::new(target_rev.clone());
    target.fail_sealed = true;
    let (mut kernel, _, maker) = setup_kernel(store, orig_rev, target_rev, target);
    let sealed_s = queue_batch(&maker, &[("sealed-bad", 10)]).remove(0);

    let gate = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(!gate.event.passed);
    assert_eq!(gate.independence.verdict, IndependenceVerdict::No);
    assert!(
        gate.independence
            .evidence
            .iter()
            .any(|e| e.contains(&sealed_s.scenario_id)),
        "expected failing sealed scenario id in {:?}",
        gate.independence.evidence
    );

    // 2. Copy scan failure names matched files
    let store2 = MemoryStore::default();
    let orig_rev2 = Rc::new(RefCell::new("orig-1".into()));
    let target_rev2 = Rc::new(RefCell::new("tgt-1".into()));
    let (mut kernel2, _, _) = setup_kernel(
        store2,
        orig_rev2,
        target_rev2.clone(),
        FakeTarget::new(target_rev2),
    );
    let gate2 = kernel2
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Fail,
                    fingerprints_digest: None,
                    reason: None,
                    matches: vec![CopyScanMatch {
                        target_path: "src/lib.rs".into(),
                        original_path: "orig/calc.py".into(),
                        snippet: "def compute(x): return x * 2".into(),
                        kind: CopyScanMatchKind::Contiguous,
                    }],
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(!gate2.event.passed);
    assert_eq!(gate2.independence.verdict, IndependenceVerdict::No);
    assert!(
        gate2
            .independence
            .evidence
            .iter()
            .any(|e| e.contains("src/lib.rs") && e.contains("orig/calc.py")),
        "expected copy scan match in {:?}",
        gate2.independence.evidence
    );

    // 3. Separate env with original files present
    let gate3 = kernel2
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Separate,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::Separate,
                    original_absent_checked: true,
                },
                original_present_paths: vec!["orig/calc.py".into()],
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::NotRun,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(!gate3.event.passed);
    assert_eq!(gate3.independence.verdict, IndependenceVerdict::No);
    assert!(
        gate3
            .independence
            .evidence
            .iter()
            .any(|e| e.contains("orig/calc.py")),
        "expected original path in {:?}",
        gate3.independence.evidence
    );

    // 4. Failing x-no-original-invocation checker
    let store4 = MemoryStore::default();
    let orig_rev4 = Rc::new(RefCell::new("orig-1".into()));
    let target_rev4 = Rc::new(RefCell::new("tgt-1".into()));
    let mut target4 = FakeTarget::new(target_rev4.clone());
    target4.checker_status = Some(EvidenceStatus::Fail);
    let checker_id = target4.checker_identity();
    let (mut kernel4, _, _) = setup_kernel(store4, orig_rev4, target_rev4, target4);
    let policy_doc = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "checks": {
            "no-orig-check": {
                "kind": "x-no-original-invocation",
                "checker": {
                    "name": checker_id.name,
                    "digest": checker_id.digest,
                },
                "scenarios": "selection",
                "bound": ["baseline-set"]
            }
        }
    })
    .to_string();
    let prop = kernel4
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc,
            reason: "pin no-orig checker".into(),
        })
        .unwrap();
    kernel4
        .decide(DecideRequest {
            proposal: prop.proposal.id.clone(),
            proposal_digest: prop.proposal.digest(),
            approve: true,
        })
        .unwrap();
    let gate4 = kernel4
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(!gate4.event.passed);
    assert_eq!(gate4.independence.verdict, IndependenceVerdict::No);
    assert!(
        gate4
            .independence
            .evidence
            .iter()
            .any(|e| e.contains("no-orig-check") && e.contains("x-no-original-invocation")),
        "expected checker failure in {:?}",
        gate4.independence.evidence
    );
}

#[test]
fn confidence_obeys_hidden_publication_rules() {
    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let (mut kernel, scenarios, _) = setup_kernel(
        store,
        orig_rev,
        target_rev.clone(),
        FakeTarget::new(target_rev),
    );
    let policy_doc = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "hidden_count": 1
    })
    .to_string();
    let prop = kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc,
            reason: "enable hidden arm".into(),
        })
        .unwrap();
    kernel
        .decide(DecideRequest {
            proposal: prop.proposal.id.clone(),
            proposal_digest: prop.proposal.digest(),
            approve: true,
        })
        .unwrap();

    let gate = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(gate.event.passed);
    assert_eq!(gate.outputs_matched, 3);
    assert_eq!(gate.outputs_total, 3);

    let agent_conf = kernel
        .agent_confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    let serialized = ata_types::json::serde_json::to_string(&agent_conf).unwrap();
    for s in &scenarios {
        assert!(
            !serialized.contains(&s.scenario_id),
            "confidence must never expose scenario ids: {serialized}"
        );
    }
    let comp = agent_conf.units[0].components.as_ref().unwrap();
    let hidden_arm = comp.arms.iter().find(|a| a.kind == "hidden").unwrap();
    assert_eq!(hidden_arm.matched, 1);
    assert_eq!(hidden_arm.total, 1);
    assert_eq!(hidden_arm.status, "pass");
}

#[test]
fn unpinned_tool_caps_independence_at_unknown_and_confidence_at_low() {
    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let s1 = make_scenario("base-1", 1);
    let original = FakeOriginal {
        scenarios: vec![(s1.clone(), 2)],
        revision: orig_rev,
    };
    let maker = Maker::default();
    let mut kernel = Kernel::new(
        Box::new(original),
        Box::new(FakeTarget::new(target_rev)),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| AT.to_owned()),
    )
    .with_sealed_inputs(Box::new(maker.clone()));
    kernel
        .init(InitRequest {
            tool: Some("calc-tool".into()),
            manifest: None,
            source: Some("python".into()),
            target: "rust".into(),
            workspace: "target".into(),
            snapshot: false,
            initial_snapshot: None,
        })
        .unwrap();
    kernel.discover().unwrap();
    kernel.record(RecordRequest { units: None }).unwrap();
    queue_batch(&maker, &[("sealed-1", 10)]);

    let gate = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: None,
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(gate.event.passed);
    assert_eq!(gate.independence.verdict, IndependenceVerdict::Unknown);

    let conf = kernel
        .confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    let s = &conf.units[0];
    assert_eq!(s.ran_independently, IndependenceVerdict::Unknown);
    assert_eq!(s.level, ConfidenceLevel::Low);
    let comp = s.components.as_ref().unwrap();
    assert_eq!(comp.mode, Some(VerificationMode::Default));
    assert_eq!(comp.tool.as_ref().map(|t| t.snapshotted), Some(false));
}

#[test]
fn strict_mode_runs_optional_checkers_and_larger_sealed_batch() {
    #[derive(Clone)]
    struct ToolDefaultsTarget {
        inner: FakeTarget,
        tool_policy: ata_types::policy::ToolPolicyDefaults,
        checkers: Vec<ata_types::policy::ToolCheckerSpec>,
        ran_checks: Rc<RefCell<Vec<String>>>,
    }

    impl TargetSide for ToolDefaultsTarget {
        fn identity(&self) -> SideIdentity {
            self.inner.identity()
        }
        fn accepts_source(&self, source: &str) -> bool {
            self.inner.accepts_source(source)
        }
        fn files(&mut self, unit: String) -> Result<Vec<String>, SideError> {
            self.inner.files(unit)
        }
        fn revision(&mut self, unit: String) -> Result<String, SideError> {
            self.inner.revision(unit)
        }
        fn prepare(&mut self, unit: String) -> Result<String, SideError> {
            self.inner.prepare(unit)
        }
        fn run(
            &mut self,
            unit: String,
            revision: String,
            scenarios: Vec<Scenario>,
        ) -> Result<ExecutionReply, SideError> {
            self.inner.run(unit, revision, scenarios)
        }
        fn checkers(&self) -> Result<Vec<ComponentIdentity>, SideError> {
            Ok(self.checkers.iter().map(|c| c.identity.clone()).collect())
        }
        fn default_policy(&self, _source: &str) -> Option<ata_types::policy::ToolPolicyDefaults> {
            Some(self.tool_policy.clone())
        }
        fn default_checkers(&self) -> Result<Vec<ata_types::policy::ToolCheckerSpec>, SideError> {
            Ok(self.checkers.clone())
        }
        fn run_check(
            &mut self,
            _unit: String,
            _revision: String,
            request: CheckerRequest,
        ) -> Result<EvidenceItem, SideError> {
            self.ran_checks.borrow_mut().push(request.check.clone());
            let spec = self
                .checkers
                .iter()
                .find(|c| c.name == request.checker)
                .unwrap();
            let scenarios_digest = ata_types::json::digest(
                ata_types::json::canonical_json(&json!(request.scenario_ids)).unwrap(),
            );
            let mut bound = BTreeMap::new();
            for key in &request.bound_keys {
                if let Some(val) = request.kernel_bound.get(key) {
                    bound.insert(key.clone(), val.clone());
                }
            }
            Ok(EvidenceItem {
                schema: ata_kernel::EVIDENCE_SCHEMA.into(),
                check: Some(request.check),
                kind: request.kind,
                claim: "ok".into(),
                scenarios_digest,
                checker: spec.identity.clone(),
                bound,
                status: EvidenceStatus::Pass,
            })
        }
    }

    let store = MemoryStore::default();
    let orig_rev = Rc::new(RefCell::new("orig-1".into()));
    let target_rev = Rc::new(RefCell::new("tgt-1".into()));
    let ran_checks = Rc::new(RefCell::new(Vec::new()));
    let target = ToolDefaultsTarget {
        inner: FakeTarget::new(target_rev),
        tool_policy: ata_types::policy::ToolPolicyDefaults {
            hidden_count: None,
            sealed: Some(ata_types::policy::ToolSealedDefaults {
                batch_size: Some(40),
                strict_batch_size: Some(100),
            }),
            copy_scan: None,
        },
        checkers: vec![
            ata_types::policy::ToolCheckerSpec {
                name: "fast".into(),
                kind: "x-fast".into(),
                optional: false,
                scenarios: ata_types::policy::CheckScenarios::Selection,
                bound: vec!["baseline-set".into()],
                identity: ComponentIdentity {
                    name: "fast".into(),
                    version: "1.0.0".into(),
                    digest: format!("sha256:{}", "1".repeat(64)),
                },
            },
            ata_types::policy::ToolCheckerSpec {
                name: "slow".into(),
                kind: "x-slow".into(),
                optional: true,
                scenarios: ata_types::policy::CheckScenarios::Selection,
                bound: vec!["baseline-set".into()],
                identity: ComponentIdentity {
                    name: "slow".into(),
                    version: "1.0.0".into(),
                    digest: format!("sha256:{}", "2".repeat(64)),
                },
            },
        ],
        ran_checks: ran_checks.clone(),
    };

    let s1 = make_scenario("base-1", 1);
    let original = FakeOriginal {
        scenarios: vec![(s1.clone(), 2)],
        revision: orig_rev,
    };
    let maker = Maker::default();
    let mut kernel = Kernel::new(
        Box::new(original),
        Box::new(target),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| AT.to_owned()),
    )
    .with_sealed_inputs(Box::new(maker.clone()));
    let snap = ToolSnapshot {
        schema: TOOL_SNAPSHOT_SCHEMA.into(),
        manifest: ata_types::json::digest("{}"),
        files: Vec::new(),
    };
    let snap_text = snap.to_canonical();
    let snap_digest = ata_types::json::digest(&snap_text);
    kernel
        .init(InitRequest {
            tool: Some("calc-tool".into()),
            manifest: None,
            source: Some("python".into()),
            target: "rust".into(),
            workspace: "target".into(),
            snapshot: true,
            initial_snapshot: Some(SnapshotCommit {
                snapshot_digest: snap_digest.clone(),
                objects: vec![StagedObject::text(snap_digest, snap_text)],
            }),
        })
        .unwrap();
    kernel.discover().unwrap();
    kernel.record(RecordRequest { units: None }).unwrap();
    // Default mode: only non-optional checker runs, the minimum is the tool's 40.
    queue_batch(&maker, &[("sealed-0", 10), ("sealed-1", 11)]);
    let def_gate = kernel
        .gate_with_options(UNIT.into(), GateOptions::default())
        .unwrap();
    assert!(def_gate.event.passed, "{:?}", def_gate.event.reasons);
    assert_eq!(def_gate.mode, VerificationMode::Default);
    assert_eq!(
        def_gate.defaults.policy,
        ata_types::policy::DefaultsSource::Tool
    );
    assert_eq!(
        def_gate.defaults.checkers,
        ata_types::policy::CheckersSource::Tool
    );
    assert_eq!(*ran_checks.borrow(), vec!["fast".to_owned()]);
    let def_conf = kernel
        .confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    assert_eq!(
        def_conf.units[0]
            .components
            .as_ref()
            .unwrap()
            .sealed
            .batch_size,
        2
    );

    // Strict mode: both checkers run, the minimum is strict_batch_size = 100.
    queue_batch(
        &maker,
        &[("sealed-2", 12), ("sealed-3", 13), ("sealed-4", 14)],
    );
    ran_checks.borrow_mut().clear();
    let strict_gate = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                mode: VerificationMode::Strict,
                ..GateOptions::default()
            },
        )
        .unwrap();
    assert!(strict_gate.event.passed, "{:?}", strict_gate.event.reasons);
    assert_eq!(strict_gate.mode, VerificationMode::Strict);
    assert_eq!(
        *ran_checks.borrow(),
        vec!["fast".to_owned(), "slow".to_owned()]
    );
    let strict_conf = kernel
        .confidence(ConfidenceRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    let sc = strict_conf.units[0].components.as_ref().unwrap();
    assert_eq!(sc.mode, Some(VerificationMode::Strict));
    assert_eq!(sc.sealed.batch_size, 3);
    assert_eq!(*maker.minimums.borrow(), [40, 100]);
}
