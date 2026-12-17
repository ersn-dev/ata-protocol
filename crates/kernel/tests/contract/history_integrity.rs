//! Signed-history integrity: baseline replacement, unauthenticated history, stale revisions.

use ata_types::api::*;
use ata_types::json::digest;
use ata_types::json::serde_json::json;
use ata_types::state::*;

use crate::harness::*;
use crate::scripted_sides::*;

#[test]
fn replacing_a_baseline_requires_approval_even_for_identical_content() {
    let mut h = Harness::new();
    let first = h.record().recorded[0].baseline_digest.clone();
    let staged = h.record();
    assert!(staged.recorded.is_empty());
    assert_eq!(staged.pending[0].candidate_digest, first);
    // Recording again reuses the pending proposal instead of minting another.
    assert_eq!(h.record().pending[0].proposal, staged.pending[0].proposal);
    assert!(h.gate().event.passed);
    h.approve(&staged.pending[0].proposal);
    let published = h.record();
    assert_eq!(published.recorded[0].baseline_digest, first);
    // An intervening publication invalidates the gate even with identical bytes.
    assert!(
        h.status()
            .reasons
            .iter()
            .any(|r| r.contains("baseline changed"))
    );
    // The approval was consumed.
    assert!(!h.record().pending.is_empty());
}

#[test]
fn unauthenticated_history_refuses_writes_and_recovery_needs_baseline_approval() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&id);
    h.set_target("rejected", 422, "target-2");
    let gate = h.gate();
    assert!(gate.event.passed);
    let historical = gate.event.contract_digest.unwrap();
    // Roll back the last line (the passing gate) while the external pin stays.
    h.store.0.borrow_mut().log.pop();
    for err in [
        h.kernel.discover().unwrap_err(),
        h.kernel.record(RecordRequest { units: None }).unwrap_err(),
        h.kernel.gate(request()).unwrap_err(),
        h.propose_contract(&contract(1, json!({}))).unwrap_err(),
        h.kernel.baseline(request()).unwrap_err(),
    ] {
        assert_eq!(err.code, ErrorCode::UnauthenticatedHistory);
    }
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert!(status.reasons.iter().any(|r| r.contains("rolled back")));
    assert_eq!(
        h.kernel.recover().unwrap().recovered,
        RecoveryReason::Rollback
    );
    assert_eq!(
        h.kernel.recover().unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    // Recovery neither keeps the unit list, nor elects a baseline, nor activates a contract.
    assert_eq!(
        h.kernel
            .record(RecordRequest {
                units: Some(vec![UNIT.into()])
            })
            .unwrap_err()
            .code,
        ErrorCode::UnknownUnit
    );
    h.kernel.discover().unwrap();
    let staged = h.record();
    assert!(
        staged.recorded.is_empty(),
        "first publication after recovery needs approval"
    );
    assert_eq!(h.status().contract_digest, None);
    let reviewed = h
        .kernel
        .proposal(ProposalRequest {
            proposal: staged.pending[0].proposal.clone(),
        })
        .unwrap();
    assert!(
        reviewed
            .review
            .iter()
            .any(|line| line.contains("unauthenticated"))
    );
    assert_eq!(reviewed.proposal.replaces, Some(None));
    h.approve(&staged.pending[0].proposal);
    assert_eq!(h.record().recorded.len(), 1);
    // The historical contract approval has no authority: 422 is a mismatch again.
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(gate.event.contract_digest.is_none());
    let report = report_object(&h, &gate.event);
    assert_eq!(
        report["contract"],
        json!({"state": "unauthenticated", "digest": historical})
    );
    assert!(report["bound"].get("contract").is_none());
    // A strict pass after recovery still becomes verified without historical authority.
    h.set_target("rejected", 500, "req-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    h.set_target("rejected", 422, "target-2");
    let again = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&again);
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn forged_decisions_in_trusted_history_are_invalid_state() {
    let mut h = Harness::new();
    h.record();
    let forged = Event::Approve(Decision {
        proposal: "p-9".into(),
        proposal_digest: digest("x"),
        at: AT.into(),
    });
    h.store.lock().unwrap().commit(forged, Vec::new()).unwrap();
    assert_eq!(
        h.kernel.gate(request()).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn stale_original_revision_fails_and_lock_contention_propagates() {
    let mut h = Harness::new();
    h.record();
    h.original_revision.set(2);
    assert!(!h.gate().event.passed);
    let _held = h.store.lock().unwrap();
    assert_eq!(
        h.kernel
            .status(StatusRequest { unit: None })
            .unwrap_err()
            .code,
        ErrorCode::Locked
    );
}
