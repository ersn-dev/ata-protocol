//! Gate outcomes and reports: statuses, missing evidence, and preflight failures.

use ata_types::api::*;
use ata_types::json::serde_json;
use ata_types::json::serde_json::json;

use crate::harness::*;
use crate::scripted_sides::*;

#[test]
fn one_and_multi_point_scenarios_share_the_gate_and_status_path() {
    let mut h = Harness::new();
    assert_eq!(h.record().recorded.len(), 1);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.comparison.unwrap();
    assert_eq!(report.points.len(), 4);
    assert_eq!(report.assertions(), 4);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn completeness_failures_are_missing_not_mismatches() {
    let mut h = Harness::new();
    h.record();
    for (target_reply, expected) in [
        (TargetReply::Drop("still"), vec!["missing"]),
        (TargetReply::Fail, vec!["missing"]),
        (TargetReply::Crash, vec!["not-run"]),
    ] {
        *h.target_reply.borrow_mut() = target_reply;
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report = gate.comparison.unwrap();
        assert_eq!(statuses(&report, "still"), expected);
        assert!(report.no_mismatch());
    }
    // The only point of a scenario silently omitted from a valid reply is missing.
    *h.target_reply.borrow_mut() = TargetReply::Drop("pong");
    let omitted = h.gate();
    assert!(!omitted.event.passed);
    let omitted = omitted.comparison.unwrap();
    assert_eq!(statuses(&omitted, "pong"), ["missing"]);
    assert_eq!(statuses(&omitted, "rejected"), ["match"]);
    assert!(omitted.no_mismatch());
    *h.target_reply.borrow_mut() = TargetReply::Duplicate;
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(gate.comparison.unwrap().unexpected.len(), 1);
}

#[test]
fn without_an_approved_contract_error_messages_are_compared() {
    // Review finding 3: an unapproved default must not relax comparison.
    let mut h = Harness::new();
    h.original
        .borrow_mut()
        .insert("pong".into(), (-1, "boom".into()));
    h.record();
    h.set_target("pong", -1, "different message");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert_eq!(statuses(&report, "pong"), ["mismatch"]);
    let point = report.points.iter().find(|p| p.point == "pong").unwrap();
    assert_eq!(
        point.outcomes[0].differences[0].path,
        "pong:$.result.error.message"
    );
    // Only an approved contract can turn message comparison off.
    let mut relaxed: serde_json::Value = serde_json::from_str(&contract(1, json!({}))).unwrap();
    relaxed["compare"]["messages"] = json!(false);
    let id = h.propose_contract(&relaxed.to_string()).unwrap();
    h.approve(&id);
    assert!(h.gate().event.passed);
}

#[test]
fn status_is_not_verified_when_gate_evidence_disappears() {
    // Review finding 4.
    let mut h = Harness::new();
    h.record();
    let gate = h.gate().event;
    assert!(gate.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    let report = gate.report_digest.clone().unwrap();
    let text = h.store.0.borrow_mut().objects.remove(&report).unwrap();
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("cannot be resolved")),
        "{:?}",
        status.reasons
    );
    h.store.0.borrow_mut().objects.insert(report, text);
    let observations = gate.observations_digest.unwrap();
    h.store.0.borrow_mut().objects.remove(&observations);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn a_failed_prepare_reports_every_planned_point_as_not_run() {
    // Review finding 8.
    let mut h = Harness::new();
    h.record();
    h.prepare_fails.set(true);
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert_eq!(report.points.len(), 4);
    assert!(
        report
            .points
            .iter()
            .all(|p| p.verdict().as_str() == "not-run")
    );
    let object = report_object(&h, &gate.event);
    assert_eq!(object["kernel_checks"]["comparison"], "not-run");
    assert_eq!(object["arms"][0]["counts"]["not-run"], 4);
}
