//! Signed gate reports validated against the evidence schema.

use ata_types::json::serde_json::json;

use crate::harness::*;

#[test]
fn signed_reports_validate_against_the_evidence_schema_for_pass_and_preflight_failure() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    // Preflight failure: a discovered unit without a baseline.
    let failed = h.gate().event;
    assert!(!failed.passed && failed.plan_digest.is_none() && failed.baseline_digest.is_none());
    let object = report_object(&h, &failed);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator
            .iter_errors(&object)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    assert!(object.get("arm_plan_digest").is_none());
    assert_eq!(object["contract"], json!({"state": "none"}));
    assert!(object.get("original_observations_digest").is_none());
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&id);
    h.set_target("rejected", 422, "target-2");
    let passed = h.gate().event;
    assert!(passed.passed);
    let object = report_object(&h, &passed);
    assert_eq!(
        object["contract"],
        json!({"state": "approved", "digest": passed.contract_digest})
    );
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator
            .iter_errors(&object)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn signed_report_for_an_ambiguous_exclusion_validates_against_the_evidence_schema() {
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"status": {
                "category": "excluded",
                "selector": {"path": "rejected:$.result.ok{\"status\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    set_ambiguous_status_target(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(
        statuses(gate.comparison.as_ref().unwrap(), "rejected"),
        ["not-run", "mismatch"]
    );
    let object = report_object(&h, &gate.event);
    assert_eq!(object["arms"][0]["unapplied"], json!(["status"]));
    let validator = evidence_validator();
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    let warning = object["warnings"][0].as_str().unwrap();
    assert!(
        warning.contains(r#"rule "status":"#) && warning.contains("does not resolve uniquely"),
        "{warning}"
    );
}
