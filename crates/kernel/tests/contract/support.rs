//! A calculator unit with any number of one-call inputs, for tests that change the pool, the
//! original, or the hidden and sealed parts.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use ata_kernel::Kernel;
use ata_kernel::compare::BuiltinComparator;
use ata_types::api::*;
use ata_types::json::serde_json::{self, Value as Json, json};
use ata_types::policy::{POLICY_SCHEMA, ToolCheckerSpec, ToolPolicyDefaults};
use ata_types::scenario::{
    ExecutionReply, Failure, Observation, PointObservation, ProducerIdentity, ProvenanceRecord,
    Scenario,
};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::{
    DiscoveredUnit, MadeBatch, MakeBatch, OriginalSide, PrerequisiteResult, SealedInputs,
    SideError, SideIdentity, TargetSide,
};
use ata_types::state::*;

use crate::{AT, MemoryStore};

pub(crate) const UNIT: &str = "calc";
/// What a failing input makes the driver print; an agent must never see it.
pub(crate) const RAW_DIAGNOSTIC: &str = "traceback in /private/original.py";

/// Results by scenario id; an input without an entry returns 0.
type Outputs = Rc<RefCell<BTreeMap<String, i64>>>;
/// The scenario ids of each run, in call order.
type Runs = Rc<RefCell<Vec<Vec<String>>>>;

fn results(outputs: &Outputs, scenarios: &[Scenario]) -> ExecutionReply {
    let outputs = outputs.borrow();
    ExecutionReply {
        observations: scenarios
            .iter()
            .map(|s| {
                let value = outputs.get(&s.scenario_id).copied().unwrap_or(0);
                let components = &s.points()[0].components;
                if !components.contains(&"stdout".to_owned()) {
                    return obs(&s.scenario_id, value);
                }
                let mut printed = json!({"stdout": {"$bytes": ""}});
                if components.contains(&"result".to_owned()) {
                    printed["result"] = json!({"ok": value});
                }
                PointObservation::new(
                    s.scenario_id.clone(),
                    "after-call".into(),
                    Observation::from_json(&printed).unwrap(),
                )
            })
            .collect(),
        failures: Vec::new(),
    }
}

fn ids(scenarios: &[Scenario]) -> Vec<String> {
    scenarios.iter().map(|s| s.scenario_id.clone()).collect()
}

struct Original {
    revision: Rc<RefCell<String>>,
    units: Rc<RefCell<Vec<String>>>,
    pool: Rc<RefCell<Vec<Scenario>>>,
    outputs: Outputs,
    unstable: Rc<RefCell<BTreeSet<String>>>,
    failing: Rc<RefCell<BTreeSet<String>>>,
    silent: Rc<RefCell<BTreeSet<String>>>,
    prerequisites: Rc<RefCell<BTreeMap<String, PrerequisiteResult>>>,
    runs: Runs,
}

impl OriginalSide for Original {
    fn identity_for(&self, source: &str) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: source.to_owned(),
            observations: Vec::new(),
        }
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredUnit>, SideError> {
        let units = self.units.borrow();
        Ok(units
            .iter()
            .map(|id| DiscoveredUnit {
                id: id.clone(),
                source: "py".into(),
            })
            .collect())
    }

    fn revision(&mut self, _unit: String, _source: String) -> Result<String, SideError> {
        Ok(self.revision.borrow().clone())
    }

    /// Only the first unit has pool inputs.
    fn pool(&mut self, unit: String) -> Result<Vec<Scenario>, SideError> {
        if unit != UNIT {
            return Ok(Vec::new());
        }
        Ok(self.pool.borrow().clone())
    }

    fn run_scenarios(
        &mut self,
        _unit: String,
        _source: String,
        scenarios: Vec<Scenario>,
    ) -> Result<(String, ExecutionReply), SideError> {
        self.runs.borrow_mut().push(ids(&scenarios));
        for id in self.unstable.borrow().iter() {
            *self.outputs.borrow_mut().entry(id.clone()).or_default() += 1;
        }
        let failing = self.failing.borrow();
        let mut reply = results(&self.outputs, &scenarios);
        reply.observations.retain(|record| {
            !failing.contains(&record.scenario_id)
                && !self.silent.borrow().contains(&record.scenario_id)
        });
        reply.failures = scenarios
            .iter()
            .filter(|s| failing.contains(&s.scenario_id))
            .map(|s| Failure {
                scenario_id: s.scenario_id.clone(),
                reason: RAW_DIAGNOSTIC.into(),
            })
            .collect();
        Ok((self.revision.borrow().clone(), reply))
    }

    fn required_commands(
        &mut self,
        _source: &str,
    ) -> Result<BTreeMap<String, PrerequisiteResult>, SideError> {
        Ok(self.prerequisites.borrow().clone())
    }
}

/// The scripted maker of sealed inputs, shared by every kernel of one harness.
#[derive(Default)]
pub(crate) struct Maker {
    /// What the next requests are answered with; once empty, nothing can be varied.
    pub(crate) answers: VecDeque<MadeBatch>,
    pub(crate) asked: Vec<MakeBatch>,
    /// Whether `has_generators` reports registered generators for every unit.
    pub(crate) generators: bool,
}

struct FakeMaker(Rc<RefCell<Maker>>);

impl SealedInputs for FakeMaker {
    fn has_generators(&self, _unit: &str) -> bool {
        self.0.borrow().generators
    }

    fn make(&mut self, request: MakeBatch) -> Result<MadeBatch, SideError> {
        let mut maker = self.0.borrow_mut();
        maker.asked.push(request);
        Ok(maker.answers.pop_front().unwrap_or_else(|| MadeBatch {
            exhausted: true,
            ..MadeBatch::default()
        }))
    }
}

struct Target {
    /// The target panics when it is asked to run one of these.
    dies_on: Rc<RefCell<BTreeSet<String>>>,
    revision: Rc<RefCell<String>>,
    asked_revisions: Rc<RefCell<usize>>,
    needs_program: Rc<RefCell<bool>>,
    checkers: Rc<RefCell<Vec<ToolCheckerSpec>>>,
    default_policy: Rc<RefCell<Option<ToolPolicyDefaults>>>,
    observations: Rc<RefCell<Vec<String>>>,
    outputs: Outputs,
    runs: Runs,
}

/// An input whose point also declares `stdout`, which the target does not support.
pub(crate) fn printing_scenario(n: i64) -> Scenario {
    let mut body = scenario(n).body;
    body["points"]["after-call"]["components"] = json!(["result", "stdout"]);
    Scenario::from_body(body).unwrap()
}

impl TargetSide for Target {
    fn identity(&self) -> SideIdentity {
        SideIdentity {
            tool: "calc-tool".into(),
            version: "1.0.0".into(),
            name: "rs".into(),
            observations: self.observations.borrow().clone(),
        }
    }

    fn revision(&mut self, _unit: String) -> Result<String, SideError> {
        *self.asked_revisions.borrow_mut() += 1;
        Ok(self.revision.borrow().clone())
    }

    fn revision_at_rest(&mut self, _unit: String) -> Result<Option<String>, SideError> {
        Ok((!*self.needs_program.borrow()).then(|| self.revision.borrow().clone()))
    }

    fn default_checkers(&self) -> Result<Vec<ToolCheckerSpec>, SideError> {
        Ok(self.checkers.borrow().clone())
    }

    fn default_policy(&self, _source: &str) -> Option<ToolPolicyDefaults> {
        self.default_policy.borrow().clone()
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
        self.runs.borrow_mut().push(ids(&scenarios));
        let dies = scenarios
            .iter()
            .any(|s| self.dies_on.borrow().contains(&s.scenario_id));
        assert!(!dies, "the fake target dies");
        Ok(results(&self.outputs, &scenarios))
    }
}

pub(crate) fn scenario(n: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "f"], ["args", [n]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap()
}

pub(crate) fn id(n: i64) -> String {
    scenario(n).scenario_id
}

pub(crate) fn sealed_entry(n: i64, out: i64, kind: BaselineKind) -> SealedEntry {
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

pub(crate) fn unit() -> UnitRequest {
    UnitRequest { unit: UNIT.into() }
}

pub(crate) struct Calc {
    pub(crate) store: MemoryStore,
    pub(crate) orig_rev: Rc<RefCell<String>>,
    pub(crate) target_rev: Rc<RefCell<String>>,
    /// How often the target was asked for its revision in the way that may build it.
    pub(crate) asked_revisions: Rc<RefCell<usize>>,
    /// Whether only a program, such as a build step, could tell the target's revision.
    pub(crate) needs_program: Rc<RefCell<bool>>,
    pub(crate) pool: Rc<RefCell<Vec<Scenario>>>,
    pub(crate) orig_out: Outputs,
    pub(crate) target_out: Outputs,
    /// Scenario ids whose result changes on every run of the original.
    pub(crate) unstable: Rc<RefCell<BTreeSet<String>>>,
    /// Scenario ids the original's driver cannot complete.
    pub(crate) failing: Rc<RefCell<BTreeSet<String>>>,
    /// Scenario ids the original's driver omits from its reply.
    pub(crate) silent: Rc<RefCell<BTreeSet<String>>>,
    /// Components the target supports.
    pub(crate) observations: Rc<RefCell<Vec<String>>>,
    pub(crate) prerequisites: Rc<RefCell<BTreeMap<String, PrerequisiteResult>>>,
    /// Checks that the tool runs by default.
    pub(crate) checkers: Rc<RefCell<Vec<ToolCheckerSpec>>>,
    /// Policy defaults that the tool declares.
    pub(crate) default_policy: Rc<RefCell<Option<ToolPolicyDefaults>>>,
    /// Units the next discovery returns.
    pub(crate) units: Rc<RefCell<Vec<String>>>,
    pub(crate) original_runs: Runs,
    pub(crate) target_runs: Runs,
    pub(crate) maker: Rc<RefCell<Maker>>,
    /// Scenario ids on which the target run dies.
    pub(crate) dies_on: Rc<RefCell<BTreeSet<String>>>,
}

impl Calc {
    /// A discovered unit whose pool holds `inputs`; both sides return ten times the input.
    pub(crate) fn discovered(inputs: &[i64]) -> Self {
        let harness = Self {
            store: MemoryStore::default(),
            orig_rev: Rc::new(RefCell::new("orig-1".into())),
            target_rev: Rc::new(RefCell::new("tgt-1".into())),
            asked_revisions: Rc::default(),
            needs_program: Rc::default(),
            pool: Rc::new(RefCell::new(inputs.iter().map(|&n| scenario(n)).collect())),
            orig_out: Outputs::default(),
            target_out: Outputs::default(),
            unstable: Rc::default(),
            failing: Rc::default(),
            silent: Rc::default(),
            observations: Rc::new(RefCell::new(vec!["result".into()])),
            prerequisites: Rc::default(),
            checkers: Rc::default(),
            default_policy: Rc::default(),
            units: Rc::new(RefCell::new(vec![UNIT.into()])),
            original_runs: Runs::default(),
            target_runs: Runs::default(),
            maker: Rc::default(),
            dies_on: Rc::default(),
        };
        for &n in inputs {
            harness.returns(n, n * 10);
        }
        let mut kernel = harness.kernel();
        kernel
            .init(InitRequest {
                manifest_name: Some("calc-tool".into()),
                manifest: None,
                source: None,
                target: "rs".into(),
                workspace: "out".into(),
                snapshot: false,
                initial_snapshot: None,
            })
            .unwrap();
        kernel.discover().unwrap();
        harness
    }

    /// The same unit with its pool recorded.
    pub(crate) fn new(inputs: &[i64]) -> Self {
        let harness = Self::discovered(inputs);
        assert_eq!(harness.record().recorded.len(), 1);
        harness
    }

    /// Both sides return `out` for input `n`.
    pub(crate) fn returns(&self, n: i64, out: i64) {
        self.orig_out.borrow_mut().insert(id(n), out);
        self.target_out.borrow_mut().insert(id(n), out);
    }

    /// The original's `python` check prints `stdout`; `ruled` when a rule accepts any stdout.
    pub(crate) fn python(&self, stdout: &str, ruled: bool) {
        let result = PrerequisiteResult {
            stdout: stdout.into(),
            ruled,
        };
        self.prerequisites
            .borrow_mut()
            .insert("python".into(), result);
    }

    pub(crate) fn kernel(&self) -> Kernel {
        let kernel = Kernel::new(
            Box::new(Original {
                revision: Rc::clone(&self.orig_rev),
                pool: Rc::clone(&self.pool),
                outputs: Rc::clone(&self.orig_out),
                unstable: Rc::clone(&self.unstable),
                failing: Rc::clone(&self.failing),
                silent: Rc::clone(&self.silent),
                prerequisites: Rc::clone(&self.prerequisites),
                units: Rc::clone(&self.units),
                runs: Rc::clone(&self.original_runs),
            }),
            Box::new(Target {
                dies_on: Rc::clone(&self.dies_on),
                revision: Rc::clone(&self.target_rev),
                asked_revisions: Rc::clone(&self.asked_revisions),
                needs_program: Rc::clone(&self.needs_program),
                checkers: Rc::clone(&self.checkers),
                default_policy: Rc::clone(&self.default_policy),
                observations: Rc::clone(&self.observations),
                outputs: Rc::clone(&self.target_out),
                runs: Rc::clone(&self.target_runs),
            }),
            Box::new(BuiltinComparator),
            Box::new(self.store.clone()),
            Box::new(|| AT.to_owned()),
        );
        kernel.with_sealed_inputs(Box::new(FakeMaker(Rc::clone(&self.maker))))
    }

    pub(crate) fn agent_kernel(&self) -> Kernel {
        let mut kernel = self.kernel();
        kernel.restrict_to_agent();
        kernel
    }

    pub(crate) fn record(&self) -> RecordResponse {
        self.kernel().record(RecordRequest { units: None }).unwrap()
    }

    /// Add inputs as an agent.
    pub(crate) fn add(&self, inputs: &[i64]) -> Result<AgentAddedInputs, ApiError> {
        self.agent_kernel()
            .add_inputs(AddInputsRequest {
                units: vec![UnitInputs {
                    unit: UNIT.into(),
                    scenarios: inputs.iter().map(|&n| scenario(n)).collect(),
                }],
            })
            .map_err(ata_kernel::sanitize_recording_error)
            .map(|mut response| {
                let entry = response.units.remove(0);
                AgentAddedInputs {
                    unit: entry.unit,
                    added: entry.added,
                    known: entry.known,
                }
            })
    }

    /// Ask for a removal as an agent; returns the proposal id.
    pub(crate) fn propose_removal(&self, inputs: &[i64]) -> Result<String, ApiError> {
        self.agent_kernel()
            .propose_removal(ProposeRemovalRequest {
                unit: UNIT.into(),
                scenario_ids: inputs.iter().map(|&n| id(n)).collect(),
                reason: "covered elsewhere".into(),
            })
            .map_err(ata_kernel::sanitize_recording_error)
            .map(|response| response.proposal.id)
    }

    pub(crate) fn review(&self, proposal: &str) -> ProposalResponse {
        self.kernel()
            .proposal(ProposalRequest {
                proposal: proposal.into(),
            })
            .unwrap()
    }

    pub(crate) fn decide(&self, proposal: &str, approve: bool) -> Result<(), ApiError> {
        let proposal_digest = self.review(proposal).proposal_digest;
        self.kernel()
            .decide(DecideRequest {
                proposal: proposal.into(),
                proposal_digest,
                approve,
            })
            .map(drop)
    }

    /// Answer the next request for sealed inputs.
    pub(crate) fn answer(&self, batch: MadeBatch) {
        self.maker.borrow_mut().answers.push_back(batch);
    }

    /// Answer the next request with all the different inputs there are.
    pub(crate) fn queue(&self, entries: Vec<SealedEntry>) {
        self.answer(MadeBatch {
            entries,
            exhausted: true,
            ..MadeBatch::default()
        });
    }

    /// Store a batch before any gate, as `reproduce` does.
    pub(crate) fn stored(&self, entries: Vec<SealedEntry>) {
        self.queue(entries);
        self.kernel().reproduce(UNIT.into(), None, None).unwrap();
    }

    /// Every request for sealed inputs so far.
    pub(crate) fn asked(&self) -> Vec<MakeBatch> {
        self.maker.borrow().asked.clone()
    }

    /// Enable or disable registered custom generators on the scripted maker.
    pub(crate) fn set_generators(&self, enabled: bool) {
        self.maker.borrow_mut().generators = enabled;
    }

    /// Approve a policy with these members beside schema, unit and revision.
    pub(crate) fn policy(&self, revision: u64, members: Json) {
        let mut policy = json!({"schema": POLICY_SCHEMA, "unit": UNIT, "revision": revision});
        for (name, value) in members.as_object().unwrap() {
            policy[name] = value.clone();
        }
        let proposal = self
            .kernel()
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy.to_string(),
                reason: "test policy".into(),
            })
            .unwrap()
            .proposal;
        self.decide(&proposal.id, true).unwrap();
    }

    pub(crate) fn propose_contract(
        &self,
        rules: Json,
        required: &[i64],
    ) -> Result<String, ApiError> {
        let mut contract = json!({
            "schema": "urn:ata-protocol:schema:contract:1",
            "unit": UNIT,
            "revision": 1,
            "compare": {"key_order": true, "messages": true},
            "rules": rules,
        });
        if !required.is_empty() {
            contract["new_requirement_scenarios"] =
                required.iter().map(|&n| scenario(n).to_json()).collect();
        }
        self.kernel()
            .propose_contract(ProposeContractRequest {
                unit: UNIT.into(),
                contract: contract.to_string(),
                reason: "test contract".into(),
            })
            .map(|response| response.proposal.id)
    }

    pub(crate) fn gate(&self) -> GateEvent {
        self.kernel().gate(unit()).unwrap().event
    }

    pub(crate) fn gate_again(&self) -> GateEvent {
        self.kernel()
            .gate_with_options(
                UNIT.into(),
                GateOptions {
                    again: true,
                    ..GateOptions::default()
                },
            )
            .unwrap()
            .event
    }

    pub(crate) fn bump_target(&self) {
        let mut rev = self.target_rev.borrow_mut();
        rev.push_str("-next");
    }

    pub(crate) fn status(&self) -> StatusEntry {
        self.kernel()
            .status(StatusRequest { unit: None })
            .unwrap()
            .units
            .remove(0)
    }

    /// Inputs of the active baseline, in recording order.
    pub(crate) fn baseline(&self) -> Vec<String> {
        ids(&self.kernel().baseline(unit()).unwrap().scenarios)
    }

    /// Scenario ids an agent sees when it compares, which are those of the inputs it can list.
    pub(crate) fn agent_sees(&self) -> BTreeSet<String> {
        let mut kernel = self.agent_kernel();
        let report = kernel.compare(unit()).unwrap().comparison;
        let points = report.points.into_iter();
        let seen: BTreeSet<_> = points.map(|point| point.scenario_id).collect();
        let inputs = kernel.agent_inputs(unit()).unwrap();
        assert_eq!(BTreeSet::from_iter(ids(&inputs.scenarios)), seen);
        if !seen.is_empty() {
            assert!(!inputs.undrawn);
        }
        seen
    }

    /// Append an event the kernel itself would not write.
    pub(crate) fn forge(&self, event: Event, objects: Vec<StagedObject>) {
        self.store.lock().unwrap().commit(event, objects).unwrap();
    }

    /// Delete a stored object, as an incomplete restore would.
    pub(crate) fn lose(&self, digest: &str) {
        let lost = self.store.0.borrow_mut().objects.remove(digest);
        assert!(lost.is_some(), "{digest} is not stored");
    }

    /// Object reads of one `baseline` call.
    pub(crate) fn baseline_reads(&self) -> usize {
        self.store.0.borrow().object_reads.set(0);
        self.kernel().baseline(unit()).unwrap();
        self.store.0.borrow().object_reads.get()
    }

    pub(crate) fn events(&self) -> Vec<Event> {
        let data = self.store.0.borrow();
        data.log.iter().map(|line| line.event.clone()).collect()
    }

    pub(crate) fn report_json(&self, gate: &GateEvent) -> Json {
        let digest = gate.report_digest.as_ref().unwrap();
        let text = self.store.0.borrow().objects.get(digest).unwrap().clone();
        serde_json::from_str(&text).unwrap()
    }
}
