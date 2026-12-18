//! Kernel tests for sealed fuzzed scenarios (ADR-030 / issue #74).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_types::api::*;
use ata_types::json::{
    digest,
    serde_json::{self, Value as Json, json},
};
use ata_types::policy::POLICY_SCHEMA;
use ata_types::scenario::{
    ExecutionReply, Observation, PointObservation, ProducerIdentity, ProvenanceRecord, Scenario,
};
use ata_types::sealed::{BaselineKind, RevealedBatch, SealedEntry};
use ata_types::sides::{
    DiscoveredUnit, OriginalSide, Recording, SideError, SideIdentity, TargetSide,
};
use ata_types::state::*;

const UNIT: &str = "calc";
const AT: &str = "2026-12-16T00:00:00Z";
const KEY: [u8; 32] = [21; 32];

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
            project_id: "2".repeat(32),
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

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        let mut data = self.0.0.borrow_mut();
        for object in objects {
            let text = String::from_utf8(object.bytes).expect("utf8 staged object");
            assert_eq!(object.digest, digest(&text));
            data.objects.entry(object.digest).or_insert(text);
        }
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

#[derive(Clone)]
struct FakeOriginal {
    revision: Rc<RefCell<String>>,
    scenarios: Vec<Scenario>,
    outputs: Rc<RefCell<BTreeMap<String, i64>>>,
    run_scenarios_calls: Rc<Cell<usize>>,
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

    fn record(&mut self, units: Vec<DiscoveredUnit>) -> Result<Vec<Recording>, SideError> {
        let outputs = self.outputs.borrow();
        Ok(units
            .into_iter()
            .map(|unit| Recording {
                unit: unit.id,
                source: unit.source,
                revision: self.revision.borrow().clone(),
                scenarios: self.scenarios.clone(),
                reply: ExecutionReply {
                    observations: self
                        .scenarios
                        .iter()
                        .map(|s| {
                            let val = outputs.get(&s.scenario_id).copied().unwrap_or(0);
                            obs(&s.scenario_id, val)
                        })
                        .collect(),
                    failures: Vec::new(),
                },
            })
            .collect())
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        self.run_scenarios_calls
            .set(self.run_scenarios_calls.get() + 1);
        let outputs = self.outputs.borrow();
        let observations = scenarios
            .iter()
            .map(|s| {
                let val = outputs.get(&s.scenario_id).copied().unwrap_or(0);
                obs(&s.scenario_id, val)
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

#[derive(Clone)]
struct FakeTarget {
    revision: Rc<RefCell<String>>,
    outputs: Rc<RefCell<BTreeMap<String, i64>>>,
    seen_runs: Rc<RefCell<Vec<Vec<String>>>>,
}

impl TargetSide for FakeTarget {
    fn identity(&self) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: "rs".into(),
            observations: vec!["result".into()],
        }
    }

    fn files(&mut self, _unit: String) -> Result<Vec<String>, SideError> {
        Ok(vec!["src/lib.rs".into()])
    }

    fn revision(&mut self, _unit: String) -> Result<String, SideError> {
        Ok(self.revision.borrow().clone())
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
        self.seen_runs
            .borrow_mut()
            .push(scenarios.iter().map(|s| s.scenario_id.clone()).collect());
        let outputs = self.outputs.borrow();
        let observations = scenarios
            .iter()
            .map(|s| {
                let val = outputs.get(&s.scenario_id).copied().unwrap_or(0);
                obs(&s.scenario_id, val)
            })
            .collect();
        Ok(ExecutionReply {
            observations,
            failures: Vec::new(),
        })
    }
}

fn scenario(n: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "f"], ["args", [n]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap()
}

fn sealed_entry(n: i64, out: i64, kind: BaselineKind) -> SealedEntry {
    let mut s = scenario(n);
    s.provenance = Some(vec![ProvenanceRecord {
        producer: ProducerIdentity {
            name: "default".into(),
            version: "0.1.0".into(),
            digest: format!("sha256:{}", "f".repeat(64)),
        },
        seed: Some(n as u64),
    }]);
    let record = obs(&s.scenario_id, out);
    SealedEntry {
        scenario: s,
        baseline_kind: kind,
        observations: vec![record],
    }
}

fn obs(scenario_id: &str, value: i64) -> PointObservation {
    PointObservation::new(
        scenario_id.to_owned(),
        "after-call".into(),
        Observation::from_json(&json!({"result": {"ok": value}})).unwrap(),
    )
}

fn schema_validators() -> (jsonschema::Validator, jsonschema::Validator) {
    let value_schema: Json =
        serde_json::from_str(include_str!("../../../../../schemas/value.schema.json")).unwrap();
    let scenario_schema: Json =
        serde_json::from_str(include_str!("../../../../../schemas/scenario.schema.json")).unwrap();
    let evidence_schema: Json =
        serde_json::from_str(include_str!("../../../../../schemas/evidence.schema.json")).unwrap();
    let batch_schema: Json = serde_json::from_str(include_str!(
        "../../../../../schemas/revealed-batch.schema.json"
    ))
    .unwrap();
    let registry = jsonschema::Registry::new()
        .add("urn:ata-protocol:schema:value:0", value_schema)
        .unwrap()
        .add("urn:ata-protocol:schema:scenario:0", scenario_schema)
        .unwrap()
        .prepare()
        .unwrap();
    let evidence = jsonschema::options()
        .with_registry(&registry)
        .build(&evidence_schema)
        .unwrap();
    let batch = jsonschema::options()
        .with_registry(&registry)
        .build(&batch_schema)
        .unwrap();
    (evidence, batch)
}

struct Harness {
    store: MemoryStore,
    orig_rev: Rc<RefCell<String>>,
    target_rev: Rc<RefCell<String>>,
    orig_out: Rc<RefCell<BTreeMap<String, i64>>>,
    target_out: Rc<RefCell<BTreeMap<String, i64>>>,
    run_scenarios_calls: Rc<Cell<usize>>,
    seen_runs: Rc<RefCell<Vec<Vec<String>>>>,
    b0_scenarios: Vec<Scenario>,
}

impl Harness {
    fn new(b0_inputs: &[i64]) -> Self {
        let b0_scenarios: Vec<Scenario> = b0_inputs.iter().map(|&n| scenario(n)).collect();
        let mut outputs = BTreeMap::new();
        for (&n, s) in b0_inputs.iter().zip(&b0_scenarios) {
            outputs.insert(s.scenario_id.clone(), n * 10);
        }
        let harness = Self {
            store: MemoryStore::default(),
            orig_rev: Rc::new(RefCell::new("orig-1".into())),
            target_rev: Rc::new(RefCell::new("tgt-1".into())),
            orig_out: Rc::new(RefCell::new(outputs.clone())),
            target_out: Rc::new(RefCell::new(outputs)),
            run_scenarios_calls: Rc::new(Cell::new(0)),
            seen_runs: Rc::new(RefCell::new(Vec::new())),
            b0_scenarios,
        };
        let mut kernel = harness.kernel();
        kernel
            .init(InitRequest {
                tool: Some("calc-tool".into()),
                manifest: None,
                source: None,
                target: "rs".into(),
                workspace: "out".into(),
                snapshot: false,
                initial_snapshot: None,
            })
            .unwrap();
        kernel.discover().unwrap();
        kernel.record(RecordRequest { units: None }).unwrap();
        harness
    }

    fn kernel(&self) -> Kernel {
        Kernel::new(
            Box::new(FakeOriginal {
                revision: Rc::clone(&self.orig_rev),
                scenarios: self.b0_scenarios.clone(),
                outputs: Rc::clone(&self.orig_out),
                run_scenarios_calls: Rc::clone(&self.run_scenarios_calls),
            }),
            Box::new(FakeTarget {
                revision: Rc::clone(&self.target_rev),
                outputs: Rc::clone(&self.target_out),
                seen_runs: Rc::clone(&self.seen_runs),
            }),
            Box::new(BuiltinComparator),
            Box::new(self.store.clone()),
            Box::new(|| AT.to_owned()),
        )
    }

    fn agent_kernel(&self) -> Kernel {
        Kernel::new_agent(
            Box::new(FakeOriginal {
                revision: Rc::clone(&self.orig_rev),
                scenarios: self.b0_scenarios.clone(),
                outputs: Rc::clone(&self.orig_out),
                run_scenarios_calls: Rc::clone(&self.run_scenarios_calls),
            }),
            Box::new(FakeTarget {
                revision: Rc::clone(&self.target_rev),
                outputs: Rc::clone(&self.target_out),
                seen_runs: Rc::clone(&self.seen_runs),
            }),
            Box::new(BuiltinComparator),
            Box::new(self.store.clone()),
            Box::new(|| AT.to_owned()),
        )
    }

    fn report_json(&self, gate: &GateEvent) -> Json {
        let digest = gate.report_digest.as_ref().unwrap();
        let text = self.store.0.borrow().objects.get(digest).unwrap().clone();
        serde_json::from_str(&text).unwrap()
    }
}

#[test]
fn seal_deduplicates_checks_revision_and_blocks_agents() {
    let h = Harness::new(&[1, 2]);
    let mut user = h.kernel();
    let mut agent = h.agent_kernel();

    // Agent cannot call seal or seal_info.
    assert_eq!(
        agent
            .seal_info(UnitRequest { unit: UNIT.into() })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        agent
            .seal(SealRequest {
                unit: UNIT.into(),
                entries: vec![sealed_entry(10, 100, BaselineKind::Reproduced)],
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let info = user.seal_info(UnitRequest { unit: UNIT.into() }).unwrap();
    assert_eq!(info.scenarios.len(), 2);
    assert_eq!(info.known_ids.len(), 2);
    assert_eq!(info.remaining, 0);

    // Seal with one B0 duplicate, one new entry, and one intra-request duplicate.
    let log_len_before = h.store.0.borrow().log.len();
    let resp = user
        .seal(SealRequest {
            unit: UNIT.into(),
            entries: vec![
                sealed_entry(1, 10, BaselineKind::Reproduced), // duplicate of B0
                sealed_entry(10, 100, BaselineKind::Reproduced),
                sealed_entry(10, 100, BaselineKind::Reproduced), // duplicate in batch
            ],
        })
        .unwrap();
    assert_eq!(resp.added, 1);
    assert_eq!(resp.skipped_duplicates, 2);
    assert_eq!(resp.remaining, 1);
    // Sealing does not write log events.
    assert_eq!(h.store.0.borrow().log.len(), log_len_before);

    // Original revision mismatch is rejected.
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let err = user
        .seal(SealRequest {
            unit: UNIT.into(),
            entries: vec![sealed_entry(11, 110, BaselineKind::Reproduced)],
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}

#[test]
fn two_phase_gate_reveals_on_failure_and_subsequent_gate_reproduces_and_verifies() {
    let (evidence_schema, batch_schema) = schema_validators();
    let h = Harness::new(&[1, 2]);
    let mut user = h.kernel();

    // Seal 2 entries: entry 10 (Reproduced, target will mismatch initially) and entry 20 (Observed, target matches).
    let e10 = sealed_entry(10, 100, BaselineKind::Reproduced);
    let e20 = sealed_entry(20, 200, BaselineKind::Observed);
    h.orig_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 100);
    h.target_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 999); // mismatch!
    h.target_out
        .borrow_mut()
        .insert(e20.scenario.scenario_id.clone(), 200);

    user.seal(SealRequest {
        unit: UNIT.into(),
        entries: vec![e10.clone(), e20.clone()],
    })
    .unwrap();

    // Configure policy sealed.batch_size = 1 so gate 1 draws only e10.
    let policy_doc = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "sealed": {"batch_size": 1}
    });
    let prop = user
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc.to_string(),
            reason: "require 1 sealed scenario per gate".into(),
        })
        .unwrap();
    user.decide(DecideRequest {
        proposal: prop.proposal.id.clone(),
        proposal_digest: prop.proposal.digest(),
        approve: true,
    })
    .unwrap();

    // Phase 1 failure: break B0 scenario 1 -> Phase 2 must NOT draw from sealed pool!
    h.target_out
        .borrow_mut()
        .insert(h.b0_scenarios[0].scenario_id.clone(), -1);
    let g0 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(!g0.event.passed);
    assert!(g0.event.revealed_digest.is_none());
    let r0 = h.report_json(&g0.event);
    evidence_schema.validate(&r0).unwrap();
    assert_eq!(r0["independence"]["sealed"]["status"], "not-run");
    assert_eq!(r0["independence"]["sealed"]["batch_size"], 0);
    assert_eq!(r0["independence"]["sealed"]["remaining"], 2);

    // Fix B0 scenario 1 -> Phase 1 passes, Phase 2 draws e10 and FAILS comparison, revealing e10!
    h.target_out
        .borrow_mut()
        .insert(h.b0_scenarios[0].scenario_id.clone(), 10);
    let g1 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(!g1.event.passed);
    let revealed_digest = g1.event.revealed_digest.as_ref().expect("revealed batch");
    let r1 = h.report_json(&g1.event);
    evidence_schema.validate(&r1).unwrap();
    assert_eq!(r1["independence"]["sealed"]["status"], "fail");
    assert_eq!(r1["independence"]["sealed"]["batch_size"], 1);
    assert_eq!(r1["independence"]["sealed"]["remaining"], 1);
    assert_eq!(
        r1["independence"]["sealed"]["revealed_digest"],
        revealed_digest.as_str()
    );
    // Validate the revealed batch object against revealed-batch.schema.json.
    let batch_text = h
        .store
        .0
        .borrow()
        .objects
        .get(revealed_digest)
        .unwrap()
        .clone();
    let batch_json: Json = serde_json::from_str(&batch_text).unwrap();
    batch_schema.validate(&batch_json).unwrap();
    let parsed_batch: RevealedBatch = batch_text.parse().unwrap();
    assert_eq!(parsed_batch.entries.len(), 1);
    assert_eq!(
        parsed_batch.entries[0].scenario.scenario_id,
        e10.scenario.scenario_id
    );

    // Now compare sees e10 (revealed) and NEVER sees e20 (unspent).
    let cmp = user.compare(UnitRequest { unit: UNIT.into() }).unwrap();
    let cmp_ids: Vec<&str> = cmp
        .comparison
        .points
        .iter()
        .map(|p| p.scenario_id.as_str())
        .collect();
    assert!(cmp_ids.contains(&e10.scenario.scenario_id.as_str()));
    assert!(!cmp_ids.contains(&e20.scenario.scenario_id.as_str()));

    // Fix e10 on target -> Gate 2 reproduces B0 + e10 (calling run_scenarios once), passes Phase 1,
    // draws e20 (Observed) in Phase 2, passes!
    h.target_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 100);
    *h.target_rev.borrow_mut() = "tgt-2".into();
    assert_eq!(h.run_scenarios_calls.get(), 0);
    let g2 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(g2.event.passed, "reasons: {:?}", g2.event.reasons);
    assert_eq!(h.run_scenarios_calls.get(), 1);
    let r2 = h.report_json(&g2.event);
    evidence_schema.validate(&r2).unwrap();
    assert_eq!(r2["independence"]["sealed"]["status"], "pass");
    assert_eq!(r2["independence"]["sealed"]["batch_size"], 1);
    assert_eq!(r2["independence"]["sealed"]["remaining"], 0);
    // Verify sealed arm carries baseline_kind = "observed" for e20.
    let sealed_arm = r2["arms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "sealed")
        .unwrap();
    assert_eq!(sealed_arm["points"][0]["baseline_kind"], "observed");

    // Status stays Verified after passing gate that published a revealed batch!
    let st = user
        .status(StatusRequest {
            unit: Some(UNIT.into()),
        })
        .unwrap();
    assert_eq!(st.units[0].status, UnitStatus::Verified);
    assert!(st.units[0].reasons.is_empty());

    // Gate 3 with 0 remaining unspent and policy.sealed.batch_size = 1 MUST fail with unavailable.
    let g3 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(!g3.event.passed);
    let r3 = h.report_json(&g3.event);
    evidence_schema.validate(&r3).unwrap();
    assert_eq!(r3["independence"]["sealed"]["status"], "unavailable");
    assert_eq!(r3["independence"]["sealed"]["batch_size"], 0);
    assert_eq!(r3["independence"]["sealed"]["remaining"], 0);
}

#[test]
fn static_hidden_partition_is_never_redrawn_when_sealed_batch_is_revealed() {
    let h = Harness::new(&[1, 2, 3, 4]);
    let mut user = h.kernel();

    // Policy with hidden_count = 1 and sealed.batch_size = 1.
    let policy_doc = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "hidden_count": 1,
        "sealed": {"batch_size": 1}
    });
    let prop = user
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc.to_string(),
            reason: "1 hidden + 1 sealed".into(),
        })
        .unwrap();
    user.decide(DecideRequest {
        proposal: prop.proposal.id.clone(),
        proposal_digest: prop.proposal.digest(),
        approve: true,
    })
    .unwrap();

    let e10 = sealed_entry(10, 100, BaselineKind::Observed);
    let e20 = sealed_entry(20, 200, BaselineKind::Observed);
    h.target_out
        .borrow_mut()
        .insert(e10.scenario.scenario_id.clone(), 100);
    h.target_out
        .borrow_mut()
        .insert(e20.scenario.scenario_id.clone(), 200);
    user.seal(SealRequest {
        unit: UNIT.into(),
        entries: vec![e10.clone(), e20.clone()],
    })
    .unwrap();

    let g1 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(g1.event.passed);
    let r1 = h.report_json(&g1.event);
    let commitment1 = r1["independence"]["hidden"]["commitment_digest"]
        .as_str()
        .unwrap()
        .to_owned();

    // Gate 2 now has e10 revealed in Phase 1 visible arm, plus draws e20 in Phase 2.
    // The static hidden partition commitment must stay identical!
    let g2 = user.gate(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(g2.event.passed);
    let r2 = h.report_json(&g2.event);
    let commitment2 = r2["independence"]["hidden"]["commitment_digest"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(commitment1, commitment2);

    // Agent compare sees e10 (revealed) in visible arm and never sees e20 (already revealed now) before reveal.
    let mut agent = h.agent_kernel();
    let cmp = agent
        .agent_compare(UnitRequest { unit: UNIT.into() })
        .unwrap();
    assert!(
        cmp.points
            .iter()
            .any(|p| p.scenario_id == e10.scenario.scenario_id)
    );
    assert!(
        cmp.points
            .iter()
            .any(|p| p.scenario_id == e20.scenario.scenario_id)
    );
}
