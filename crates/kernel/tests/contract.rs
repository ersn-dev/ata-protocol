//! Kernel API contracts over isolated in-memory roles and state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use ata_kernel::Kernel;
use ata_types::api::*;
use ata_types::compare::{CaseReport, Comparator, CompareReport, CompareRequest, Status};
use ata_types::idl::{Idl, Unit};
use ata_types::protocol::{Check, RoleError, RunCase, SourceRole, TargetRole};
use ata_types::state::*;
use ata_types::trace::{Observed, Trace};

const UNIT: &str = "demo/f";
const AT: &str = "2026-12-04T12:00:00Z";
const KEY: [u8; 32] = [14; 32];
const IDL: &str = r#"{"schema":"urn:ata-protocol:schema:idl:0","units":[{"id":"demo/f","kind":"function","params":[],"returns":{"type":"int","bits":32,"signed":true}}]}"#;

fn trace(revision: &str, output: u8) -> String {
    format!(
        "{{\"schema\":\"urn:ata-protocol:schema:trace:0\",\"unit\":\"{UNIT}\",\"source\":{{\"lang\":\"test\",\"revision\":\"{revision}\"}},\"compare\":{{\"key_order\":false,\"messages\":false}},\"observes\":[]}}\n{{\"args\":[],\"result\":{{\"ok\":{output}}}}}\n"
    )
}

#[derive(Default)]
struct Data {
    session: Option<Session>,
    idl: Option<String>,
    baseline: Option<String>,
    decisions: Vec<DecisionEvent>,
    audit: Vec<AuditEvent>,
    locked: bool,
}

#[derive(Clone, Default)]
struct MemoryStore(Rc<RefCell<Data>>);

struct Transaction(MemoryStore);

impl Store for MemoryStore {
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

    fn initialize(
        &mut self,
        source: RoleBinding,
        target: RoleBinding,
        out: String,
    ) -> Result<Session, ApiError> {
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            repo_id: "1".repeat(32),
            source,
            target,
            out,
        };
        self.0.0.borrow_mut().session = Some(session.clone());
        Ok(session)
    }

    fn artifact(&self, artifact: Artifact) -> Result<Option<String>, ApiError> {
        let data = self.0.0.borrow();
        Ok(match artifact {
            Artifact::Idl => data.idl.clone(),
            Artifact::Trace(unit) => {
                assert_eq!(unit, UNIT);
                data.baseline.clone()
            }
        })
    }

    fn decisions(&self) -> Result<Vec<DecisionEvent>, ApiError> {
        Ok(self.0.0.borrow().decisions.clone())
    }
    fn audit(&self) -> Result<Vec<AuditEvent>, ApiError> {
        Ok(self.0.0.borrow().audit.clone())
    }

    fn append_decision(&mut self, event: DecisionEvent) -> Result<(), ApiError> {
        self.0
            .0
            .borrow_mut()
            .decisions
            .push(event.to_canonical().parse()?);
        Ok(())
    }

    fn commit(&mut self, event: AuditEvent, contents: Vec<String>) -> Result<(), ApiError> {
        let mut data = self.0.0.borrow_mut();
        let persisted = event.to_canonical().parse()?;
        let commits = event.into_artifact_commits();
        assert_eq!(commits.len(), contents.len());
        for (commit, text) in commits.into_iter().zip(contents) {
            match commit.artifact {
                Artifact::Idl => data.idl = Some(text),
                Artifact::Trace(_) => data.baseline = Some(text),
            }
        }
        data.audit.push(persisted);
        Ok(())
    }

    fn verification_key(&self, _: String) -> Result<Option<SigningKey>, ApiError> {
        Ok(Some(SigningKey::new(KEY)))
    }
    fn signing_key(&mut self, _: String) -> Result<SigningKey, ApiError> {
        Ok(SigningKey::new(KEY))
    }
}

struct Source {
    revision: Rc<Cell<u8>>,
    output: Rc<Cell<u8>>,
    record_reply: Rc<RefCell<Option<Vec<String>>>>,
}

impl SourceRole for Source {
    fn discover(&mut self) -> Result<Idl, RoleError> {
        Ok(IDL.parse().unwrap())
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        assert_eq!(unit, UNIT);
        Ok(self.revision.get().to_string())
    }

    fn record(&mut self, units: Vec<String>) -> Result<Vec<String>, RoleError> {
        assert_eq!(units, [UNIT]);
        if let Some(reply) = self.record_reply.borrow_mut().take() {
            return Ok(reply);
        }
        Ok(vec![trace(
            &self.revision.get().to_string(),
            self.output.get(),
        )])
    }
}

struct Target {
    revision: Rc<Cell<u8>>,
    output: Rc<Cell<u8>>,
    omit_check: Rc<Cell<bool>>,
    duplicate_case: Rc<Cell<bool>>,
    drift_on_check: Rc<Cell<bool>>,
}

impl TargetRole for Target {
    fn required_checks(&self) -> Vec<String> {
        vec!["format".into()]
    }
    fn scaffold(&mut self, unit: Unit) -> Result<Vec<String>, RoleError> {
        assert_eq!(unit.id, UNIT);
        Ok(vec!["demo.test".into()])
    }
    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        assert_eq!(unit, UNIT);
        Ok(self.revision.get().to_string())
    }
    fn prepare(&mut self, unit: String) -> Result<String, RoleError> {
        self.revision(unit)
    }
    fn run(
        &mut self,
        unit: Unit,
        revision: String,
        observes: Vec<String>,
        cases: Vec<RunCase>,
    ) -> Result<Vec<Observed>, RoleError> {
        assert_eq!(unit.id, UNIT);
        assert_eq!(revision, self.revision.get().to_string());
        assert!(observes.is_empty());
        let trace: Trace = trace(&revision, self.output.get()).parse().unwrap();
        let mut observed: Vec<_> = cases
            .into_iter()
            .map(|case| {
                assert!(case.args.is_empty());
                Observed {
                    case_id: case.case_id,
                    observation: trace.cases[0].observation.clone(),
                }
            })
            .collect();
        if self.duplicate_case.get() {
            observed.push(observed[0].clone());
        }
        Ok(observed)
    }
    fn check(&mut self, unit: String, revision: String) -> Result<Vec<Check>, RoleError> {
        assert_eq!(revision, self.revision(unit)?);
        if self.drift_on_check.get() {
            self.revision.set(self.revision.get() + 1);
        }
        Ok(if self.omit_check.get() {
            Vec::new()
        } else {
            vec![Check {
                id: "format".into(),
                passed: true,
                detail: None,
            }]
        })
    }
}

struct DigestComparator;

impl Comparator for DigestComparator {
    fn compare(&self, request: CompareRequest) -> CompareReport {
        let mut stale_accepts = Vec::new();
        let cases = request
            .trace
            .cases
            .into_iter()
            .map(|case| {
                let id = case.case_id();
                let actual = request
                    .observed
                    .iter()
                    .find(|entry| entry.case_id == id)
                    .map(|entry| entry.observation.digest());
                let status =
                    if actual.as_deref() == Some(&case.observation.digest()) {
                        if request.accepted.iter().any(|a| a.case_id == id) {
                            stale_accepts.push(id.clone());
                        }
                        Status::Match
                    } else if request.accepted.iter().any(|a| {
                        a.case_id == id && actual.as_deref() == Some(&a.observation_digest)
                    }) {
                        Status::Accepted
                    } else {
                        Status::Mismatch
                    };
                CaseReport {
                    case_id: id,
                    status,
                    diffs: Vec::new(),
                }
            })
            .collect();
        CompareReport {
            cases,
            unexpected: Vec::new(),
            stale_accepts,
        }
    }
}

struct Harness {
    kernel: Kernel,
    store: MemoryStore,
    source_revision: Rc<Cell<u8>>,
    source_output: Rc<Cell<u8>>,
    target_revision: Rc<Cell<u8>>,
    target_output: Rc<Cell<u8>>,
    omit_check: Rc<Cell<bool>>,
    duplicate_case: Rc<Cell<bool>>,
    record_reply: Rc<RefCell<Option<Vec<String>>>>,
    drift_on_check: Rc<Cell<bool>>,
}

impl Harness {
    fn new() -> Self {
        let store = MemoryStore::default();
        let source_revision = Rc::new(Cell::new(1));
        let source_output = Rc::new(Cell::new(1));
        let target_revision = Rc::new(Cell::new(1));
        let target_output = Rc::new(Cell::new(1));
        let omit_check = Rc::new(Cell::new(false));
        let duplicate_case = Rc::new(Cell::new(false));
        let record_reply = Rc::new(RefCell::new(None));
        let drift_on_check = Rc::new(Cell::new(false));
        let source = Source {
            revision: source_revision.clone(),
            output: source_output.clone(),
            record_reply: record_reply.clone(),
        };
        let target = Target {
            revision: target_revision.clone(),
            output: target_output.clone(),
            omit_check: omit_check.clone(),
            duplicate_case: duplicate_case.clone(),
            drift_on_check: drift_on_check.clone(),
        };
        let kernel = Kernel::new(
            Box::new(source),
            Box::new(target),
            Box::new(DigestComparator),
            Box::new(store.clone()),
            Box::new(|| AT.into()),
        );
        Self {
            kernel,
            store,
            source_revision,
            source_output,
            target_revision,
            target_output,
            omit_check,
            duplicate_case,
            record_reply,
            drift_on_check,
        }
    }

    fn init(&mut self) {
        let binding = |role: &str| RoleBinding {
            plugin: "test".into(),
            role: role.into(),
        };
        self.kernel
            .init(InitRequest {
                source: binding("src"),
                target: binding("dst"),
                out: "port".into(),
            })
            .unwrap();
        self.kernel.discover().unwrap();
    }

    fn record(&mut self) -> Result<RecordResponse, ApiError> {
        self.kernel.record(RecordRequest { units: None })
    }
    fn verify(&mut self) -> VerifyResponse {
        self.kernel.verify(request()).unwrap()
    }
    fn gate(&mut self) -> GateEvent {
        self.kernel.gate(request()).unwrap().event
    }
    fn status(&mut self) -> StatusEntry {
        self.kernel
            .status(StatusRequest { unit: None })
            .unwrap()
            .units
            .remove(0)
    }
    fn propose(
        &mut self,
        action: Action,
        case_id: Option<String>,
    ) -> Result<ProposeResponse, ApiError> {
        self.kernel.propose(ProposeRequest {
            unit: UNIT.into(),
            action,
            case_id,
            reason: "reviewed".into(),
        })
    }
    fn accept(&mut self) -> Proposal {
        let case = self.verify().report.cases[0].case_id.clone();
        self.propose(Action::Accept, Some(case)).unwrap().proposal
    }
    fn approve(&mut self, p: &Proposal) {
        self.kernel
            .decide(DecideRequest {
                proposal: p.id.clone(),
                proposal_digest: p.digest(),
                approve: true,
            })
            .unwrap();
    }
}

fn request() -> UnitRequest {
    UnitRequest { unit: UNIT.into() }
}

#[test]
fn lifecycle_accepts_one_actual_observation_then_rerecords() {
    let mut h = Harness::new();
    assert_eq!(h.kernel.discover().unwrap_err().code, ErrorCode::NoSession);
    h.init();
    assert_eq!(h.status().status, UnitStatus::Discovered);
    assert_eq!(h.kernel.scaffold(request()).unwrap().files, ["demo.test"]);
    let baseline = h.record().unwrap().recorded.remove(0);
    assert_eq!(h.status().status, UnitStatus::Recorded);
    assert_eq!(h.record().unwrap_err().code, ErrorCode::BaselineExists);
    let case = h.verify().report.cases[0].case_id.clone();
    assert_eq!(
        h.propose(Action::Accept, Some(case)).unwrap_err().code,
        ErrorCode::NoMismatch
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);

    h.target_output.set(2);
    let proposal = h.accept();
    assert_eq!(h.verify().report.cases[0].status, Status::Mismatch);
    h.approve(&proposal);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(
        gate.trace_hash.as_deref(),
        Some(baseline.trace_hash.as_str())
    );
    assert_eq!(gate.counts.accepted, 1);
    assert_eq!(
        gate.approvals_digest,
        GateEvent::approvals_digest([proposal.digest()].into())
    );
    assert_eq!(h.status().status, UnitStatus::Verified);

    h.target_output.set(1);
    h.target_revision.set(2);
    assert_eq!(h.status().status, UnitStatus::Recorded);
    assert!(h.gate().reasons.iter().any(|r| r.contains("stale accept")));
    h.source_output.set(2);
    h.source_revision.set(2);
    let rerecord = h.propose(Action::ReRecord, None).unwrap().proposal;
    h.approve(&rerecord);
    let new_baseline = h.record().unwrap().recorded.remove(0);
    assert_ne!(baseline.trace_hash, new_baseline.trace_hash);
    assert_eq!(h.status().status, UnitStatus::Recorded);
    h.target_output.set(2);
    assert!(h.gate().passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn forged_approval_cannot_cover_a_mismatch_or_block_the_user() {
    let mut h = Harness::new();
    h.init();
    h.record().unwrap();
    h.target_output.set(2);
    let proposal = h.accept();
    let forged = DecisionEvent::Approve(Decision {
        proposal: proposal.id.clone(),
        proposal_digest: proposal.digest(),
        at: AT.into(),
        sig: None,
    })
    .sign(&SigningKey::new([0; 32]));
    h.store
        .0
        .borrow_mut()
        .decisions
        .push(forged.to_canonical().parse().unwrap());
    assert_eq!(h.verify().report.cases[0].status, Status::Mismatch);
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons
            .iter()
            .any(|r| r.contains("unverifiable approval"))
    );
    assert_eq!(h.status().unverifiable_decisions, [proposal.id.as_str()]);
    h.approve(&proposal);
    assert!(h.gate().passed);
}

#[test]
fn unsigned_and_foreign_gate_lines_do_not_verify() {
    let mut h = Harness::new();
    h.init();
    h.record().unwrap();
    let mut gate = h.gate();
    gate.sig = None;
    for forged in [gate.clone(), gate.sign(&SigningKey::new([0; 32]))] {
        let event = AuditEvent::Gate(forged).to_canonical().parse().unwrap();
        let mut data = h.store.0.borrow_mut();
        data.audit
            .retain(|event| !matches!(event, AuditEvent::Gate(_)));
        data.audit.push(event);
        drop(data);
        let status = h.status();
        assert_eq!(status.status, UnitStatus::Recorded);
        assert!(
            status
                .reasons
                .iter()
                .any(|reason| reason.contains("unverifiable gate"))
        );
    }
}

#[test]
fn an_interrupted_record_is_invisible_and_an_edited_baseline_fails_gate() {
    let mut h = Harness::new();
    h.init();
    h.store.0.borrow_mut().baseline = Some(trace("1", 1));
    assert_eq!(h.status().status, UnitStatus::Discovered);
    assert_eq!(
        h.kernel.verify(request()).unwrap_err().code,
        ErrorCode::NotRecorded
    );
    h.record().unwrap();
    h.store.0.borrow_mut().baseline = Some(trace("1", 2));
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons
            .iter()
            .any(|r| r.contains("invalid_state_file"))
    );
    assert_ne!(h.status().status, UnitStatus::Verified);
}

#[test]
fn baseline_returns_only_the_committed_trace_without_writing_evidence() {
    let mut h = Harness::new();
    h.init();
    h.store.0.borrow_mut().baseline = Some(trace("1", 1));
    assert_eq!(
        h.kernel.baseline(request()).unwrap_err().code,
        ErrorCode::NotRecorded
    );
    let recorded = h.record().unwrap().recorded.remove(0);
    let audit = h.store.0.borrow().audit.clone();
    h.source_revision.set(2);
    let baseline = h.kernel.baseline(request()).unwrap();
    assert_eq!(baseline.header.revision, "1");
    assert_eq!(baseline.trace_hash(), recorded.trace_hash);
    assert_eq!(h.store.0.borrow().audit, audit);
    h.store.0.borrow_mut().baseline = Some(trace("1", 2));
    assert_eq!(
        h.kernel.baseline(request()).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn decide_requires_the_exact_proposal_the_user_reviewed() {
    let mut h = Harness::new();
    h.init();
    h.record().unwrap();
    let proposal = h.propose(Action::ReRecord, None).unwrap().proposal;
    let request = ProposalRequest {
        proposal: proposal.id,
    };
    let reviewed = h.kernel.proposal(request.clone()).unwrap();
    assert_eq!(reviewed.proposal.reason, "reviewed");
    {
        let mut data = h.store.0.borrow_mut();
        let DecisionEvent::Propose(proposal) = &mut data.decisions[0] else {
            panic!("expected proposal");
        };
        proposal.reason = "changed after confirmation".into();
    }
    let result = h.kernel.decide(DecideRequest {
        proposal: request.proposal.clone(),
        proposal_digest: reviewed.proposal_digest,
        approve: true,
    });
    assert_eq!(result.unwrap_err().code, ErrorCode::ProposalChanged);
    assert_eq!(h.store.0.borrow().decisions.len(), 1);
    let reviewed_again = h.kernel.proposal(request).unwrap();
    let accepted = h
        .kernel
        .decide(DecideRequest {
            proposal: reviewed_again.proposal.id,
            proposal_digest: reviewed_again.proposal_digest.clone(),
            approve: true,
        })
        .unwrap();
    assert_eq!(
        accepted.decision.proposal_digest,
        reviewed_again.proposal_digest
    );
}

#[test]
fn gate_rechecks_source_observations_and_requires_exact_target_evidence() {
    let mut h = Harness::new();
    h.init();
    h.record().unwrap();
    h.source_output.set(2);
    assert!(
        h.gate()
            .reasons
            .iter()
            .any(|r| r.contains("not reproducible"))
    );
    h.source_output.set(1);
    h.duplicate_case.set(true);
    assert!(
        h.gate()
            .reasons
            .iter()
            .any(|r| r.contains("one observation"))
    );
    h.duplicate_case.set(false);
    h.omit_check.set(true);
    assert!(
        h.gate()
            .reasons
            .iter()
            .any(|r| r.contains("required check ids"))
    );
}

#[test]
fn malformed_source_outputs_publish_no_recording() {
    let mut h = Harness::new();
    h.init();
    for reply in [
        vec![],
        vec![trace("1", 1), trace("1", 1)],
        vec![trace("1", 1).replace(UNIT, "wrong unit")],
        vec![trace("other revision", 1)],
    ] {
        *h.record_reply.borrow_mut() = Some(reply);
        assert_eq!(h.record().unwrap_err().code, ErrorCode::RoleFailure);
        assert_eq!(h.status().status, UnitStatus::Discovered);
    }
    h.record().unwrap();
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn gate_cannot_pass_when_the_checked_target_revision_does_not_remain_current() {
    let mut h = Harness::new();
    h.init();
    h.record().unwrap();
    h.drift_on_check.set(true);
    let event = h.gate();
    assert!(!event.passed);
    assert_eq!(event.target_revision.as_deref(), Some("1"));
    assert!(
        event
            .reasons
            .iter()
            .any(|r| r.contains("target revision changed during gate"))
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn kernel_propagates_lock_contention() {
    let mut h = Harness::new();
    h.init();
    let guard = h.store.lock().unwrap();
    assert_eq!(
        h.kernel
            .status(StatusRequest { unit: None })
            .unwrap_err()
            .code,
        ErrorCode::Locked
    );
    drop(guard);
    assert_eq!(h.status().status, UnitStatus::Discovered);
}
