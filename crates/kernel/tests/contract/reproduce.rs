//! Kernel tests for `reproduce`, `--env local` / `--env separate`, `policy:1` environment &
//! copy_scan settings, and `evidence:1` execution_isolation & copy_scan reporting (issue #80).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_types::api::*;
use ata_types::json::{
    digest, parse_strict,
    serde_json::{Value as Json, json},
};
use ata_types::policy::{CopyScanPolicy, POLICY_SCHEMA};
use ata_types::scenario::{ExecutionReply, PointObservation, Scenario};
use ata_types::sides::{DiscoveredUnit, OriginalSide, SideError, SideIdentity, TargetSide};
use ata_types::state::*;

const UNIT: &str = "calc";
const AT: &str = "2026-12-16T00:00:00Z";
const KEY: [u8; 32] = [42; 32];

#[derive(Default)]
struct Data {
    session: Option<Session>,
    objects: BTreeMap<String, String>,
    private: BTreeMap<String, String>,
    rng_counter: u64,
    log: Vec<LogEvent>,
    pin: Option<Head>,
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
            project_id: "3".repeat(32),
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
        for object in objects {
            let text = String::from_utf8(object.bytes).expect("utf8 staged object");
            assert_eq!(object.digest, digest(&text));
            data.objects.entry(object.digest).or_insert(text);
        }
        Ok(())
    }

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        self.store_objects(objects)?;
        let mut data = self.0.0.borrow_mut();
        let log = LogEvent::new(
            event,
            data.log.last().map(LogEvent::head),
            &SigningKey::new(KEY),
        )?;
        data.pin = Some(log.head());
        data.log.push(log.clone());
        Ok(log)
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError> {
        let mut data = self.0.0.borrow_mut();
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            data.rng_counter = data.rng_counter.wrapping_add(1);
            out.extend_from_slice(&data.rng_counter.to_le_bytes());
        }
        out.truncate(len);
        Ok(out)
    }

    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError> {
        self.0.0.borrow_mut().private.insert(key, content);
        Ok(())
    }

    fn get_private(&self, key: String) -> Result<Option<String>, ApiError> {
        Ok(self.0.0.borrow().private.get(&key).cloned())
    }
}

fn scenario(seed: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "add"], ["args", [seed, 1]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap()
}

fn obs(scenario_id: &str, value: i64) -> PointObservation {
    PointObservation::from_json(
        &json!({
            "scenario_id": scenario_id,
            "point": "after-call",
            "observation": { "result": { "ok": value } }
        }),
        false,
    )
    .unwrap()
}

#[derive(Clone)]
struct FakeOriginal {
    revision: Rc<RefCell<String>>,
    scenarios: Vec<Scenario>,
    runs: Rc<Cell<usize>>,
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
            source: "py".into(),
        }])
    }

    fn revision(&mut self, _unit: String, _source: String) -> Result<String, SideError> {
        Ok(self.revision.borrow().clone())
    }

    fn pool(&mut self, _unit: String) -> Result<Vec<Scenario>, SideError> {
        Ok(self.scenarios.clone())
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        self.runs.set(self.runs.get() + 1);
        let reply = ExecutionReply {
            observations: scenarios
                .iter()
                .enumerate()
                .map(|(i, s)| obs(&s.scenario_id, i as i64 + 10))
                .collect(),
            failures: Vec::new(),
        };
        Ok((self.revision.borrow().clone(), reply))
    }
}

/// Original side stub that panics if any execution method is ever invoked.
struct PanickingOriginal;

impl OriginalSide for PanickingOriginal {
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
    revision: String,
}

impl TargetSide for FakeTarget {
    fn identity(&self) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: "rs".into(),
            observations: Vec::new(),
        }
    }

    fn files(&mut self, _unit: String) -> Result<Vec<String>, SideError> {
        Ok(vec!["src/lib.rs".into()])
    }

    fn revision(&mut self, _unit: String) -> Result<String, SideError> {
        Ok(self.revision.clone())
    }

    fn prepare(&mut self, _unit: String) -> Result<String, SideError> {
        Ok(self.revision.clone())
    }

    fn run(
        &mut self,
        _unit: String,
        _revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, SideError> {
        Ok(ExecutionReply {
            observations: scenarios
                .iter()
                .enumerate()
                .map(|(i, s)| obs(&s.scenario_id, i as i64 + 10))
                .collect(),
            failures: Vec::new(),
        })
    }
}

fn evidence_validator() -> jsonschema::Validator {
    let value_schema = parse_strict(include_str!("../../../../schemas/value.schema.json")).unwrap();
    let scenario_schema =
        parse_strict(include_str!("../../../../schemas/scenario.schema.json")).unwrap();
    let evidence_schema =
        parse_strict(include_str!("../../../../schemas/evidence.schema.json")).unwrap();
    let registry = jsonschema::Registry::new()
        .add("urn:ata-protocol:schema:value:0", value_schema)
        .unwrap()
        .add("urn:ata-protocol:schema:scenario:0", scenario_schema)
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&evidence_schema)
        .unwrap()
}

fn setup_recorded_session() -> (MemoryStore, FakeOriginal, Kernel) {
    let store = MemoryStore::default();
    let original = FakeOriginal {
        revision: Rc::new(RefCell::new("orig-rev-1".into())),
        scenarios: vec![scenario(1), scenario(2)],
        runs: Rc::new(Cell::new(0)),
    };
    let target = FakeTarget {
        revision: "target-rev-1".into(),
    };
    let mut kernel = Kernel::new(
        Box::new(original.clone()),
        Box::new(target),
        Box::new(BuiltinComparator),
        Box::new(store.clone()),
        Box::new(|| AT.to_owned()),
    );
    kernel
        .init(InitRequest {
            tool: Some("calc-tool".into()),
            manifest: None,
            source: None,
            target: "rs".into(),
            workspace: "rs".into(),
            snapshot: false,
            initial_snapshot: None,
        })
        .unwrap();
    kernel.discover().unwrap();
    kernel.record(RecordRequest { units: None }).unwrap();
    (store, original, kernel)
}

fn read_report(store: &MemoryStore, event: &GateEvent) -> Json {
    let digest = event.report_digest.as_deref().unwrap();
    let text = store.0.borrow().objects.get(digest).unwrap().clone();
    parse_strict(&text).unwrap()
}

fn adopt_policy(kernel: &mut Kernel, policy_json: Json) {
    let proposed = kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_json.to_string(),
            reason: "test policy".into(),
        })
        .unwrap();
    let review = kernel
        .proposal(ProposalRequest {
            proposal: proposed.proposal.id.clone(),
        })
        .unwrap();
    kernel
        .decide(DecideRequest {
            proposal: proposed.proposal.id,
            proposal_digest: review.proposal_digest,
            approve: true,
        })
        .unwrap();
}

#[test]
fn reproduce_and_separate_gate_pass_without_invoking_original_side() {
    let (store, _original, mut local_kernel) = setup_recorded_session();
    let fp_text = r#"{"fingerprints":[]}"#;
    let fp_digest = digest(fp_text);

    let rep = local_kernel
        .reproduce(
            UNIT.into(),
            Some(fp_digest.clone()),
            Some(StagedObject::text(fp_digest.clone(), fp_text.into())),
        )
        .unwrap();
    assert_eq!(rep.unit, UNIT);
    assert_eq!(rep.original_revision, "orig-rev-1");
    assert_eq!(rep.fingerprints_digest.as_deref(), Some(fp_digest.as_str()));

    let latest = local_kernel.latest_reproduce(UNIT).unwrap().unwrap();
    assert_eq!(latest.fingerprints_digest, Some(fp_digest.clone()));
    assert_eq!(
        latest.original_observations_digest,
        rep.original_observations_digest
    );

    // Construct a separate-env kernel whose OriginalSide panics on any execution call.
    let mut separate_kernel = Kernel::new(
        Box::new(PanickingOriginal),
        Box::new(FakeTarget {
            revision: "target-rev-1".into(),
        }),
        Box::new(BuiltinComparator),
        Box::new(store.clone()),
        Box::new(|| AT.to_owned()),
    );

    let gate = separate_kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Separate,
                mode: VerificationMode::Default,
                again: false,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::Separate,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Pass,
                    fingerprints_digest: Some(fp_digest.clone()),
                    reason: None,
                    matches: Vec::new(),
                    too_small_files: vec!["src/tiny.rs".into()],
                }),
            },
        )
        .unwrap();

    assert!(gate.event.passed, "reasons: {:?}", gate.event.reasons);
    assert_eq!(gate.event.original_revision.as_deref(), Some("orig-rev-1"));

    let report = read_report(&store, &gate.event);
    evidence_validator().validate(&report).unwrap();
    assert_eq!(report["kernel_checks"]["bindings"], "pass");
    assert_eq!(report["kernel_checks"]["baseline_reproduction"], "pass");
    assert_eq!(
        report["original_observations_digest"],
        rep.original_observations_digest
    );
    assert_eq!(
        report["independence"]["execution_isolation"],
        json!({"method": "separate", "original_absent_checked": true})
    );
    assert_eq!(
        report["independence"]["copy_scan"],
        json!({
            "status": "pass",
            "fingerprints_digest": fp_digest,
            "too_small_files": ["src/tiny.rs"]
        })
    );
}

#[test]
fn local_gate_reuses_trusted_reproduce_without_running_the_original_again() {
    let (_store, original, mut kernel) = setup_recorded_session();
    let recorded = original.runs.get();

    kernel.reproduce(UNIT.into(), None, None).unwrap();
    assert_eq!(original.runs.get(), recorded + 1);

    let gate = kernel
        .gate_with_options(UNIT.into(), GateOptions::default())
        .unwrap();
    assert!(gate.event.passed, "reasons: {:?}", gate.event.reasons);
    assert_eq!(original.runs.get(), recorded + 1);
}

#[test]
fn separate_gate_fails_when_reproduce_missing_or_original_present_or_policy_violated() {
    let (store, _original, mut kernel) = setup_recorded_session();
    let validator = evidence_validator();

    // 1. Separate gate without prior Event::Reproduce fails (and never calls OriginalSide).
    let mut separate_kernel = Kernel::new(
        Box::new(PanickingOriginal),
        Box::new(FakeTarget {
            revision: "target-rev-1".into(),
        }),
        Box::new(BuiltinComparator),
        Box::new(store.clone()),
        Box::new(|| AT.to_owned()),
    );
    let missing = separate_kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Separate,
                mode: VerificationMode::Default,
                again: false,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::Separate,
                    original_absent_checked: true,
                },
                original_present_paths: Vec::new(),
                copy_scan: None,
            },
        )
        .unwrap();
    assert!(!missing.event.passed);
    assert!(
        missing
            .event
            .reasons
            .iter()
            .any(|r| r.contains("trusted reproduce event"))
    );
    validator
        .validate(&read_report(&store, &missing.event))
        .unwrap();

    // Record a valid reproduce event, then check original_present_paths failure.
    kernel.reproduce(UNIT.into(), None, None).unwrap();
    let present = separate_kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Separate,
                mode: VerificationMode::Default,
                again: false,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::Separate,
                    original_absent_checked: true,
                },
                original_present_paths: vec!["py/calc.py".into()],
                copy_scan: None,
            },
        )
        .unwrap();
    assert!(!present.event.passed);
    assert!(
        present
            .event
            .reasons
            .iter()
            .any(|r| r.contains("py/calc.py"))
    );
    validator
        .validate(&read_report(&store, &present.event))
        .unwrap();

    // 3. Adopt policy requiring environment: separate; running local gate fails.
    adopt_policy(
        &mut kernel,
        json!({
            "schema": POLICY_SCHEMA,
            "unit": UNIT,
            "revision": 1,
            "environment": "separate",
            "copy_scan": { "ignore": ["gen/"] }
        }),
    );
    let active = kernel.active_policy(UNIT).unwrap();
    assert_eq!(active.environment, Some(GateEnvironment::Separate));
    assert_eq!(
        active.copy_scan,
        Some(CopyScanPolicy {
            ignore: vec!["gen/".into()]
        })
    );

    let local_fail = kernel
        .gate_with_options(UNIT.into(), GateOptions::default())
        .unwrap();
    assert!(!local_fail.event.passed);
    assert!(
        local_fail
            .event
            .reasons
            .iter()
            .any(|r| r.contains("gate policy requires --env separate"))
    );
    let local_report = read_report(&store, &local_fail.event);
    assert_eq!(
        local_report["independence"]["execution_isolation"],
        json!({"method": "none", "original_absent_checked": false})
    );
    validator.validate(&local_report).unwrap();
}

#[test]
fn copy_scan_fail_and_not_applicable_propagate_into_evidence_report() {
    let (store, _original, mut kernel) = setup_recorded_session();
    let validator = evidence_validator();

    let failed = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                again: false,
                isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: false,
                },
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::Fail,
                    fingerprints_digest: Some(digest("fps")),
                    reason: None,
                    matches: vec![CopyScanMatch {
                        target_path: "rs/src/lib.rs".into(),
                        original_path: "py/calc.py".into(),
                        snippet: "fn compute_total(x: i64)".into(),
                        kind: CopyScanMatchKind::Contiguous,
                    }],
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(!failed.event.passed);
    assert!(failed.event.reasons.iter().any(|r| {
        r.contains("rs/src/lib.rs")
            && r.contains("py/calc.py")
            && r.contains("fn compute_total(x: i64)")
    }));
    let fail_report = read_report(&store, &failed.event);
    validator.validate(&fail_report).unwrap();
    assert_eq!(fail_report["independence"]["copy_scan"]["status"], "fail");
    assert_eq!(
        fail_report["independence"]["copy_scan"]["matches"][0]["kind"],
        "contiguous"
    );

    let na = kernel
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                env: GateEnvironment::Local,
                mode: VerificationMode::Default,
                again: true,
                isolation: ExecutionIsolation::default(),
                original_present_paths: Vec::new(),
                copy_scan: Some(CopyScanReport {
                    status: CopyScanStatus::NotApplicable,
                    fingerprints_digest: None,
                    reason: Some("no fingerprints available".into()),
                    matches: Vec::new(),
                    too_small_files: Vec::new(),
                }),
            },
        )
        .unwrap();
    assert!(na.event.passed, "reasons: {:?}", na.event.reasons);
    let na_report = read_report(&store, &na.event);
    validator.validate(&na_report).unwrap();
    assert_eq!(
        na_report["independence"]["copy_scan"],
        json!({
            "status": "not-applicable",
            "reason": "no fingerprints available"
        })
    );
}

#[test]
fn policy_review_flags_environment_relaxation_and_copy_scan_ignore_additions() {
    let (_store, _original, mut kernel) = setup_recorded_session();
    adopt_policy(
        &mut kernel,
        json!({
            "schema": POLICY_SCHEMA,
            "unit": UNIT,
            "revision": 1,
            "environment": "separate",
            "copy_scan": { "ignore": ["a.rs"] }
        }),
    );

    let proposed = kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: json!({
                "schema": POLICY_SCHEMA,
                "unit": UNIT,
                "revision": 2,
                "environment": "local",
                "copy_scan": { "ignore": ["a.rs", "b.rs"] }
            })
            .to_string(),
            reason: "relax for debugging".into(),
        })
        .unwrap();
    let review = kernel
        .proposal(ProposalRequest {
            proposal: proposed.proposal.id,
        })
        .unwrap();
    assert!(
        review
            .review
            .iter()
            .any(|line| line.contains("environment: separate -> local")),
        "review: {:?}",
        review.review
    );
    assert!(
        review
            .review
            .iter()
            .any(|line| line.contains("weakened: gate environment relaxed from separate")),
        "review: {:?}",
        review.review
    );
    assert!(
        review
            .review
            .iter()
            .any(|line| line.contains("copy_scan.ignore:") && line.contains("b.rs")),
        "review: {:?}",
        review.review
    );
    assert!(
        review
            .review
            .iter()
            .any(|line| line.contains("weakened: copy_scan.ignore added \"b.rs\"")),
        "review: {:?}",
        review.review
    );
}

#[test]
fn reproduction_fails_naming_a_source_prerequisite_whose_stdout_changed() {
    let mut h = crate::Harness::new();
    let python = |stdout: &str| python_result(stdout, false);
    *h.original_prerequisites.borrow_mut() = python("Python 3.12.1");
    h.record();
    *h.original_prerequisites.borrow_mut() = python("Python 3.13.0");
    let err = h
        .kernel
        .reproduce(crate::UNIT.into(), None, None)
        .unwrap_err();
    assert!(
        err.message.contains("\"python\"") && err.message.contains("stdout"),
        "{}",
        err.message
    );
    // Without a trusted reproduce event, a local gate re-records the original and fails the same way.
    let gate = h.gate().event;
    assert!(!gate.passed);
    assert!(
        gate.reasons.iter().any(|r| r.contains("\"python\"")),
        "{:?}",
        gate.reasons
    );
    let report = crate::report_object(&h, &gate);
    assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
    // The recorded stdout reproduces again.
    *h.original_prerequisites.borrow_mut() = python("Python 3.12.1");
    h.kernel.reproduce(crate::UNIT.into(), None, None).unwrap();
}

fn python_result(
    stdout: &str,
    ruled: bool,
) -> BTreeMap<String, ata_types::sides::PrerequisiteResult> {
    BTreeMap::from([(
        "python".to_owned(),
        ata_types::sides::PrerequisiteResult {
            stdout: stdout.to_owned(),
            ruled,
        },
    )])
}

#[test]
fn a_ruled_source_prerequisite_reproduces_with_other_stdout_but_an_unruled_one_does_not() {
    let mut h = crate::Harness::new();
    *h.original_prerequisites.borrow_mut() = python_result("Python 3.12.1", false);
    h.record();
    // The same new stdout without a rule is drift, in reproduce and in the local gate.
    *h.original_prerequisites.borrow_mut() = python_result("Python 3.13.0", false);
    let err = h
        .kernel
        .reproduce(crate::UNIT.into(), None, None)
        .unwrap_err();
    assert!(err.message.contains("\"python\""), "{}", err.message);
    assert!(!h.gate().event.passed);
    // A passed rule accepts the new stdout: the local gate re-records and passes, then reproduce does.
    *h.original_prerequisites.borrow_mut() = python_result("Python 3.13.0", true);
    let gate = h.gate_again().event;
    assert!(gate.passed, "{:?}", gate.reasons);
    h.kernel.reproduce(crate::UNIT.into(), None, None).unwrap();
}
