//! Kernel trust and comparison contracts over isolated in-memory sides and state.
//!
//! The sides are deliberately shape-free: the scenarios' steps are opaque action names and
//! the kernel sees only `(scenario_id, point)` keys, components and observation values.

mod agent_api;
mod configured_checks;
mod evidence_schema;
mod gate_report;
mod harness;
mod hidden_partition;
mod hidden_secrecy;
mod history_integrity;
mod may_differ_and_new_requirement;
mod policy_approval;
mod reproduction;
mod scripted_sides;
mod snapshot;
mod unsupported_units;

use ata_types::api::*;
use ata_types::compare::{ComparisonInForce, ComparisonSource};
use ata_types::contract::CompareSettings;
use ata_types::json::digest;
use ata_types::json::serde_json;
use ata_types::json::serde_json::json;
use ata_types::scenario::{Observation, Scenario};
use ata_types::state::*;

use crate::harness::*;
use crate::scripted_sides::*;

#[test]
fn must_change_meets_the_expectation_and_the_excluded_field_is_not_verified() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    // A proposal alone has no authority: the 422 target still fails.
    h.set_target("rejected", 422, "target-2");
    assert!(!h.gate().event.passed);
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.comparison.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["excluded", "meets-new-expectation", "match"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    // Baseline, expectation and target stay separate evidence sources.
    assert_eq!(
        point.baseline.as_ref().unwrap().to_json()["result"]["ok"]["$map"][0][1],
        500
    );
    assert_eq!(
        point.target.as_ref().unwrap().to_json()["result"]["ok"]["$map"][0][1],
        422
    );
    assert_eq!(
        point.outcomes[1].expectation.as_ref().unwrap()["result"]["ok"]["$map"][0][1],
        422
    );
    assert!(report.warnings.is_empty());
    assert_eq!(h.status().status, UnitStatus::Verified);
    // A target that still returns 500 is rejected at the selected path.
    h.set_target("rejected", 500, "target-2");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    assert_eq!(point.outcomes[1].status.as_str(), "mismatch");
    assert_eq!(
        point.outcomes[1].differences[0].path,
        "rejected:$.result.ok{\"status\"}"
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn an_expectation_equal_to_the_baseline_warns_without_changing_the_verdict() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(500))).unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed);
    assert_eq!(gate.comparison.unwrap().warnings.len(), 1);
}

#[test]
fn a_gate_with_only_exclusions_cannot_pass() {
    let mut h = Harness::new();
    h.record();
    let rules = json!({
        "a": {"category": "excluded", "selector": {"path": "created:$"}},
        "b": {"category": "excluded", "selector": {"path": "rejected:$"}},
        "c": {"category": "excluded", "selector": {"path": "still:$"}},
        "d": {"category": "excluded", "selector": {"path": "pong:$.result"}},
    });
    let id = h.propose_contract(&contract(1, rules)).unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r.contains("no behavioral assertion"))
    );
    assert_eq!(gate.comparison.unwrap().assertions(), 0);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn invalid_category_rules_and_excluded_selectors_are_refused_at_proposal() {
    let mut h = Harness::new();
    h.record();
    let baseline_free = Scenario::from_body(json!({
        "steps": [{"action": "new_feature", "input": 42}],
        "points": {"newpt": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let bf_id = baseline_free.scenario_id.clone();

    // `may-differ` forbids root path and `expected`.
    for bad in [
        json!({"r": {"category": "may-differ", "selector": {"scenario": multi_id(), "path": "created:$"}}}),
        json!({"r": {
            "category": "may-differ",
            "selector": {"scenario": multi_id(), "path": "created:$.result"},
            "expected": {"result": {"ok": 1}}
        }}),
        // `new-requirement` requires scenario, root path, expected, and must not have a baseline.
        json!({"r": {
            "category": "new-requirement",
            "selector": {"path": "created:$"},
            "expected": {"result": {"ok": 1}}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": multi_id(), "path": "created:$.result"},
            "expected": {"result": {"ok": 1}}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": multi_id(), "path": "created:$"},
            "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}
        }}),
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"},
            "expected": {"result": {"ok": 42}}
        }}),
    ] {
        let err = h.propose_contract(&contract(1, bad.clone())).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{bad}");
    }

    // `new_requirement_scenarios` cannot duplicate, overlap baselines, or lack a `new-requirement` rule.
    let mut dup: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": bf_id, "path": "newpt:$"},
            "expected": {"result": {"ok": 42}}
        }}),
    ))
    .unwrap();
    dup["new_requirement_scenarios"] = json!([baseline_free.to_json(), baseline_free.to_json()]);
    assert_eq!(
        h.propose_contract(&dup.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    let mut unused: serde_json::Value = serde_json::from_str(&contract(1, json!({}))).unwrap();
    unused["new_requirement_scenarios"] = json!([baseline_free.to_json()]);
    assert_eq!(
        h.propose_contract(&unused.to_string()).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    let mut overlaps_baseline: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"r": {
            "category": "new-requirement",
            "selector": {"scenario": multi_id(), "path": "created:$"},
            "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}
        }}),
    ))
    .unwrap();
    overlaps_baseline["new_requirement_scenarios"] = json!([scenarios()[0].to_json()]);
    assert_eq!(
        h.propose_contract(&overlaps_baseline.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    let unknown = json!({"r": {"category": "excluded", "selector": {"scenario": multi_id(), "path": "nowhere:$"}}});
    assert_eq!(
        h.propose_contract(&contract(1, unknown)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let overlapping = json!({
        "a": {"category": "excluded", "selector": {"path": "created:$.result"}},
        "b": {"category": "excluded", "selector": {"path": "created:$.result.ok"}},
    });
    assert_eq!(
        h.propose_contract(&contract(1, overlapping))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[test]
fn contract_approval_binds_the_current_prior_and_revisions_invalidate_verdicts() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    let rival = h.propose_contract(&contract(1, json!({}))).unwrap();
    h.approve(&first);
    // The rival was proposed against no contract; that prior is no longer current.
    let reviewed = h
        .kernel
        .proposal(ProposalRequest {
            proposal: rival.clone(),
        })
        .unwrap();
    let err = h
        .kernel
        .decide(DecideRequest {
            proposal: rival,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProposalChanged);
    h.set_target("rejected", 422, "target-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    // Version must increment by one; a metadata-only revision still invalidates the gate.
    assert!(h.propose_contract(&contract(3, status_rules(422))).is_err());
    let mut revised: serde_json::Value =
        serde_json::from_str(&contract(2, status_rules(422))).unwrap();
    revised["x-note"] = json!("metadata only");
    let second = h.propose_contract(&revised.to_string()).unwrap();
    h.approve(&second);
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("contract changed"))
    );
}

#[test]
fn an_unreadable_approved_contract_is_a_state_failure_not_the_default() {
    for corrupt in [false, true] {
        let mut h = Harness::new();
        h.record();
        let id = h.propose_contract(&contract(1, json!({}))).unwrap();
        h.approve(&id);
        let address = h.status().contract_digest.unwrap();
        if corrupt {
            h.store
                .0
                .borrow_mut()
                .objects
                .insert(address.clone(), "{}".into());
        } else {
            h.store.0.borrow_mut().objects.remove(&address);
        }
        assert_eq!(
            h.kernel.compare(request()).unwrap_err().code,
            ErrorCode::InvalidStateFile
        );
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(gate.event.contract_digest.is_none());
        let report = report_object(&h, &gate.event);
        assert_eq!(
            report["contract"],
            json!({"state": "approved", "digest": address})
        );
        assert!(report["bound"].get("contract").is_none());
        assert_eq!(report["kernel_checks"]["bindings"], "fail");
        assert_eq!(report["kernel_checks"]["baseline_reproduction"], "not-run");
    }
}

#[test]
fn contract_review_refuses_noncanonical_objects_even_at_their_correct_hash() {
    let mut h = Harness::new();
    let text = format!("{}\n", contract(1, status_rules(422)));
    let address = digest(&text);
    h.store
        .lock()
        .unwrap()
        .commit(
            Event::Propose(Proposal {
                id: "p-1".into(),
                at: AT.into(),
                unit: UNIT.into(),
                action: Action::SetContract,
                candidate_digest: None,
                replaces: None,
                contract_digest: Some(address.clone()),
                prior_contract_digest: Some(None),
                policy_digest: None,
                prior_policy_digest: None,
                reason: "review".into(),
            }),
            vec![StagedObject::text(address, text)],
        )
        .unwrap();
    let err = h
        .kernel
        .proposal(ProposalRequest {
            proposal: "p-1".into(),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(err.message.contains("not canonical"), "{err}");
}

#[test]
fn contract_revision_review_shows_old_and_new_assertions() {
    // Review finding 5: 422 back to 500 under the same rule id must be visible.
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let mut rules = status_rules(500);
    rules["request-id"]["category"] = json!("excluded");
    rules.as_object_mut().unwrap().remove("request-id");
    let second = h.propose_contract(&contract(2, rules)).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review
        .join("\n");
    assert!(review.contains("old: must-change"), "{review}");
    assert!(
        review.contains(r#"expecting {"result":{"ok":{"$map":[["status",422]]}}}"#),
        "{review}"
    );
    assert!(
        review.contains(r#"expecting {"result":{"ok":{"$map":[["status",500]]}}}"#),
        "{review}"
    );
    assert!(review.contains("removed rule \"request-id\""), "{review}");
    assert!(review.contains("compare settings"), "{review}");
}

#[test]
fn contract_revision_review_identifies_a_removed_assertion() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let second = h.propose_contract(&contract(2, json!({}))).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review;
    let removed = review
        .iter()
        .find(|line| line.starts_with(r#"removed rule "status": "#))
        .unwrap();
    assert!(
        removed.contains(&format!(
            r#"must-change rejected:$.result.ok{{"status"}} in {} expecting {{"result":{{"ok":{{"$map":[["status",422]]}}}}}}"#,
            multi_id()
        )),
        "{removed}"
    );
    assert!(removed.contains("weakened"), "{removed}");
}

#[test]
fn root_expectations_must_assert_exactly_the_declared_components() {
    // Review finding 10.
    let mut h = Harness::new();
    h.record();
    let empty = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$"}, "expected": {}}});
    assert_eq!(
        h.propose_contract(&contract(1, empty)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    let undeclared = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$.stdout"},
        "expected": {"stdout": {"$bytes": ""}}}});
    assert_eq!(
        h.propose_contract(&contract(1, undeclared))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    let whole = json!({"r": {"category": "must-change",
        "selector": {"scenario": multi_id(), "path": "created:$"},
        "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}}});
    assert!(h.propose_contract(&contract(1, whole)).is_ok());
}

#[test]
fn ambiguous_target_does_not_suppress_expectation_equal_to_baseline_warning() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(500))).unwrap();
    h.approve(&id);
    set_ambiguous_status_target(&h);

    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("equals the baseline")),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("does not resolve uniquely")),
        "{:?}",
        report.warnings
    );
}

#[test]
fn contract_review_notes_error_native_relaxation_and_rejects_native_selector_when_disabled() {
    let mut h = Harness::new();
    h.record();

    let invalid = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": false},
        "rules": {
            "native-rule": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.error.native"}
            }
        }
    });
    let err = h.propose_contract(&invalid.to_string()).unwrap_err();
    assert!(err.message.contains("native selector"), "{err:?}");

    let relaxed = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": false},
        "rules": {}
    });
    let id = h.propose_contract(&relaxed.to_string()).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: id })
        .unwrap()
        .review
        .join("\n");
    assert!(review.contains("error_native true -> false"), "{review}");
    assert!(
        review.contains("relaxed: native error names are no longer compared"),
        "{review}"
    );
}

#[test]
fn tool_compare_applies_without_contract_and_unit_contract_overrides_it() {
    let mut h = Harness::new();
    // Original produces an error at the "rejected" point; target produces the same kind with
    // a different native error name and message.
    *h.original_rejected.borrow_mut() = Some(
        Observation::from_json(&json!({
            "result": {"error": {"kind": "error", "native": "ValueError", "message": "bad input"}}
        }))
        .unwrap(),
    );
    *h.target_reply.borrow_mut() = TargetReply::Observation(
        "rejected",
        Observation::from_json(&json!({
            "result": {"error": {"kind": "error", "native": "InvalidInput", "message": "different"}}
        }))
        .unwrap(),
    );
    h.record();

    // Without tool compare, default exact settings apply and comparison fails.
    let cmp_default = h.kernel.compare(request()).unwrap();
    assert_eq!(
        cmp_default.comparison_in_force,
        ComparisonInForce {
            settings: CompareSettings::default(),
            source: ComparisonSource::Default,
        }
    );
    assert_eq!(cmp_default.errors_checked_by_kind_only, 0);
    assert!(!cmp_default.comparison.no_mismatch());

    // With tool compare relaxing messages and error_native, compare and gate pass without a unit contract.
    let tool_settings = CompareSettings {
        key_order: true,
        messages: false,
        error_native: false,
    };
    h.default_compare.set(Some(tool_settings));

    let cmp_tool = h.kernel.compare(request()).unwrap();
    assert_eq!(
        cmp_tool.comparison_in_force,
        ComparisonInForce {
            settings: tool_settings,
            source: ComparisonSource::Tool,
        }
    );
    assert_eq!(cmp_tool.errors_checked_by_kind_only, 1);
    assert!(cmp_tool.comparison.no_mismatch());

    let gate_tool = h.gate();
    assert!(gate_tool.event.passed, "{:?}", gate_tool.event.reasons);
    assert_eq!(
        gate_tool.comparison_in_force,
        ComparisonInForce {
            settings: tool_settings,
            source: ComparisonSource::Tool,
        }
    );
    assert_eq!(gate_tool.errors_checked_by_kind_only, 1);

    // An approved unit contract overrides the tool comparison settings, and initial contract
    // review diffs against the tool comparison settings.
    let strict_contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": false, "error_native": true},
        "rules": {}
    });
    let id = h.propose_contract(&strict_contract.to_string()).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest {
            proposal: id.clone(),
        })
        .unwrap()
        .review
        .join("\n");
    assert!(
        review.contains("messages false -> false, error_native false -> true"),
        "{review}"
    );
    assert!(!review.contains("relaxed:"), "{review}");
    h.approve(&id);

    let cmp_contract = h.kernel.compare(request()).unwrap();
    assert_eq!(
        cmp_contract.comparison_in_force,
        ComparisonInForce {
            settings: CompareSettings {
                key_order: true,
                messages: false,
                error_native: true,
            },
            source: ComparisonSource::Contract,
        }
    );
    assert_eq!(cmp_contract.errors_checked_by_kind_only, 0);
    assert!(!cmp_contract.comparison.no_mismatch());

    let gate_contract = h.gate();
    assert!(!gate_contract.event.passed);
    assert_eq!(
        gate_contract.comparison_in_force.source,
        ComparisonSource::Contract
    );
    assert_eq!(gate_contract.errors_checked_by_kind_only, 0);
}
