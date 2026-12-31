//! Contract rules and comparison plans: expectations, `may_differ`, `new_requirement`,
//! proposal validation, tool compare settings, and record/discover support.

use crate::support::{Calc, scenario};
use crate::*;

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
fn may_differ_reports_match_vs_differs_as_allowed_and_fails_on_sibling_mismatch() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"request-id": {
                "category": "may-differ",
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);

    // 1. Identical target -> `may-differ` reports `match` (distinct from `differs-as-allowed`).
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts.get("differs-as-allowed"), None);
    assert_eq!(gate.event.counts["match"], 5);
    assert_eq!(
        statuses(gate.comparison.as_ref().unwrap(), "rejected"),
        ["match", "match"]
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );

    // 2. Allowed sub-path differs -> `differs-as-allowed`, kept distinct from `match`, gate passes.
    h.set_target("rejected", 500, "target-2");
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["differs-as-allowed"], 1);
    assert_eq!(gate.event.counts["match"], 4);
    let report = gate.comparison.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["differs-as-allowed", "match"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    assert_eq!(
        point.outcomes[0].differences[0].path,
        "rejected:$.result.ok{\"id\"}"
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    assert_eq!(h.status().status, UnitStatus::Verified);

    // 3. Sibling preserved field differs -> `preserve` fails with `mismatch`.
    h.set_target("rejected", 422, "target-2");
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert_eq!(
        statuses(&report, "rejected"),
        ["differs-as-allowed", "mismatch"]
    );
    let point = report
        .points
        .iter()
        .find(|p| p.point == "rejected")
        .unwrap();
    assert_eq!(
        point.outcomes[1].differences[0].path,
        "rejected:$.result.ok{\"status\"}"
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
}

#[test]
fn may_differ_preserves_non_vacuity_and_does_not_relax_baseline_reproduction() {
    // Non-vacuity: `may-differ` + `excluded` covering all components evaluates 0 assertions.
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({
                "a": {"category": "excluded", "selector": {"path": "created:$"}},
                "b": {"category": "may-differ", "selector": {"path": "rejected:$.result"}},
                "c": {"category": "excluded", "selector": {"path": "still:$"}},
                "d": {"category": "excluded", "selector": {"path": "pong:$"}},
            }),
        ))
        .unwrap();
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

    // Baseline reproduction: `may-differ` does not relax original replay.
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"request-id": {
                "category": "may-differ",
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    h.original
        .borrow_mut()
        .insert("rejected".into(), (500, "req-drifted".into()));
    let gate = h.gate();
    assert!(!gate.event.passed);
    let object = report_object(&h, &gate.event);
    assert_eq!(object["kernel_checks"]["baseline_reproduction"], "fail");
}

#[test]
fn match_type_lets_the_original_change_a_value_but_not_its_type() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"request-id": {
                "category": "match-type",
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    // Original and target each return their own id.
    h.original
        .borrow_mut()
        .insert("rejected".into(), (500, "req-drifted".into()));
    h.set_target("rejected", 500, "req-other");
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = gate.comparison.as_ref().unwrap();
    assert_eq!(
        statuses(report, "rejected"),
        ["differs-as-allowed", "match"]
    );
    let object = report_object(&h, &gate.event);
    assert_eq!(object["kernel_checks"]["baseline_reproduction"], "pass");
    assert!(object.to_string().contains(r#""accepted_by":"user""#));
    assert!(validator.is_valid(&object));

    *h.original_rejected.borrow_mut() = Some(
        Observation::from_json(&json!({"result": {"ok": {"$map": [["status", 500], ["id", 7]]}}}))
            .unwrap(),
    );
    let gate = h.gate_again();
    assert!(!gate.event.passed);
    let object = report_object(&h, &gate.event);
    assert_eq!(object["kernel_checks"]["baseline_reproduction"], "fail");
}

#[test]
fn a_gate_that_only_checks_types_is_vacuous() {
    // A result always leaves something for preserve, so the unit only prints.
    let h = Calc::discovered(&[]);
    h.observations.borrow_mut().push("stdout".into());
    let mut body = scenario(1).body;
    body["points"]["after-call"]["components"] = json!(["stdout"]);
    h.pool.borrow_mut().push(Scenario::from_body(body).unwrap());
    h.record();
    assert!(h.gate().passed);
    let rules = json!({"out": {
        "category": "match-type",
        "selector": {"path": "after-call:$.stdout"}
    }});
    let proposal = h.propose_contract(rules, &[]).unwrap();
    h.decide(&proposal, true).unwrap();
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons
            .iter()
            .any(|r| r.contains("no behavioral assertion")),
        "{:?}",
        gate.reasons
    );
}

#[test]
fn a_type_check_is_reviewed_as_a_relaxation() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let second = h
        .propose_contract(&contract(
            2,
            json!({"status": {
                "category": "match-type",
                "selector": {"path": "rejected:$.result.ok"}
            }}),
        ))
        .unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review
        .join("\n");
    for line in [
        r#"weakened: rule "status" turns an assertion into a type check"#,
        "baseline reproduction",
        "whole component or result branch",
        r#"every scenario at point "rejected""#,
    ] {
        assert!(review.contains(line), "{line:?} not in {review}");
    }
}

#[test]
fn new_requirement_evaluates_baseline_free_scenarios_and_validates_schema() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();

    let extra = Scenario::from_body(json!({
        "steps": [{"action": "new_feature", "input": 7}],
        "points": {
            "added": {"after_step": 0, "components": ["result"]},
            "ignored": {"after_step": 0, "components": ["result"]}
        }
    }))
    .unwrap();
    let extra_id = extra.scenario_id.clone();

    // Multi-point `new_requirement_scenarios` without covering the second point is refused.
    let mut incomplete: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"req": {
            "category": "new-requirement",
            "selector": {"scenario": extra_id, "path": "added:$"},
            "expected": {"result": {"ok": 77}}
        }}),
    ))
    .unwrap();
    incomplete["new_requirement_scenarios"] = json!([extra.to_json()]);
    assert_eq!(
        h.propose_contract(&incomplete.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Covering `added` with `new-requirement` and `ignored` with root `excluded` succeeds.
    let mut doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req": {
                "category": "new-requirement",
                "selector": {"scenario": extra_id, "path": "added:$"},
                "expected": {"result": {"ok": 77}}
            },
            "ign": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    doc["new_requirement_scenarios"] = json!([extra.to_json()]);
    let id = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&id);

    // 1. Target meets expectation -> `meets-requirement`, no baseline on the point.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 77}})).unwrap(),
    );
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "ignored".into()),
        Observation::from_json(&json!({"result": {"ok": "ignored-val"}})).unwrap(),
    );
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["match"], 4);
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["excluded"], 1);
    let report = gate.comparison.unwrap();
    assert_eq!(report.assertions(), 5);
    let added = report.points.iter().find(|p| p.point == "added").unwrap();
    assert!(added.baseline.is_none());
    assert!(added.target.is_some());
    assert_eq!(added.outcomes[0].status.as_str(), "meets-requirement");
    assert_eq!(
        added.outcomes[0].expectation.as_ref().unwrap(),
        &json!({"result": {"ok": 77}})
    );
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    let added_json = object["arms"][0]["points"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["point"] == "added")
        .unwrap();
    assert!(added_json.get("baseline").is_none());
    assert!(added_json.get("baseline_kind").is_none());
    assert_eq!(h.status().status, UnitStatus::Verified);

    // 2. Target fails expectation -> `mismatch` at `added:$.result.ok`.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 88}})).unwrap(),
    );
    let gate = h.gate_again();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    let added = report.points.iter().find(|p| p.point == "added").unwrap();
    assert_eq!(added.outcomes[0].status.as_str(), "mismatch");
    assert_eq!(added.outcomes[0].differences[0].path, "added:$.result.ok");
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    assert_eq!(h.status().status, UnitStatus::Recorded);

    // 3. Missing target observation for baseline-free scenario -> `missing` (incomplete).
    h.extra_target
        .borrow_mut()
        .remove(&(extra_id.clone(), "added".into()));
    let gate = h.gate_again();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert_eq!(statuses(&report, "added"), ["missing"]);
    assert!(report.no_mismatch());

    // 4. A pool input that the approved contract requires is not recorded: the user decided
    // its expected result, and the original's result must not take its place.
    let mut conflict_h = Harness::new();
    let baseline_scenario = scenarios()[0].clone();
    let mut conflict_doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req_created": {
                "category": "new-requirement",
                "selector": {"scenario": multi_id(), "path": "created:$"},
                "expected": {"result": {"ok": {"$map": [["status", 201], ["id", "req-1"]]}}}
            },
            "ign_rejected": {
                "category": "excluded",
                "selector": {"scenario": multi_id(), "path": "rejected:$"}
            },
            "ign_still": {
                "category": "excluded",
                "selector": {"scenario": multi_id(), "path": "still:$"}
            }
        }),
    ))
    .unwrap();
    conflict_doc["new_requirement_scenarios"] = json!([baseline_scenario.to_json()]);
    let pid = conflict_h
        .propose_contract(&conflict_doc.to_string())
        .unwrap();
    conflict_h.approve(&pid);
    conflict_h.record();
    let recorded = conflict_h.kernel.baseline(request()).unwrap().scenarios;
    assert_eq!(recorded.len(), 1);
    assert_ne!(recorded[0].scenario_id, multi_id());
    for scenario in scenarios() {
        for point in scenario.points() {
            let (status, id) = &original_values()[&point.name];
            conflict_h.extra_target.borrow_mut().insert(
                (scenario.scenario_id.clone(), point.name),
                observation(*status, id),
            );
        }
    }
    let gate = conflict_h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["match"], 1);
}

#[test]
fn ambiguous_may_differ_grants_nothing_and_fails_on_difference() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"status": {
                "category": "may-differ",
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
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
}

#[test]
fn contract_schema_agrees_with_may_differ_and_new_requirement_rules() {
    let schema_json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "urn:ata-protocol:schema:value:0",
            schema_json(include_str!("../../../../schemas/value.schema.json")),
        )
        .unwrap()
        .add(
            "urn:ata-protocol:schema:scenario:0",
            schema_json(include_str!("../../../../schemas/scenario.schema.json")),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let schema = jsonschema::options()
        .with_registry(&registry)
        .build(&schema_json(include_str!(
            "../../../../schemas/contract.schema.json"
        )))
        .unwrap();

    let sid = multi_id();
    let valid_cases = [
        contract(
            1,
            json!({"md": {"category": "may-differ", "selector": {"path": "rejected:$.result.ok{\"id\"}"}}}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"scenario": sid, "path": "added:$"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
    ];
    for text in valid_cases {
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(schema.is_valid(&value), "{text}");
        assert!(
            ata_types::contract::Contract::parse(&text).is_ok(),
            "{text}"
        );
    }

    let invalid_cases = [
        contract(
            1,
            json!({"md": {"category": "may-differ", "selector": {"path": "rejected:$"}}}),
        ),
        contract(
            1,
            json!({"md": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.ok"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"path": "added:$"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"scenario": sid, "path": "added:$.result"},
                "expected": {"result": {"ok": 1}}
            }}),
        ),
        contract(
            1,
            json!({"nr": {
                "category": "new-requirement",
                "selector": {"scenario": sid, "path": "added:$"}
            }}),
        ),
    ];
    for text in invalid_cases {
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(!schema.is_valid(&value), "schema accepted {text}");
        assert!(
            ata_types::contract::Contract::parse(&text).is_err(),
            "reader accepted {text}"
        );
    }
}

#[test]
fn zero_baseline_unit_transitions_from_discovered_to_verified_via_new_requirement() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    // Never call h.record(): the unit starts in `Discovered` with zero baseline.
    assert_eq!(h.status().status, UnitStatus::Discovered);

    let extra = Scenario::from_body(json!({
        "steps": [{"action": "zero-baseline-op"}],
        "points": {
            "added": {"after_step": 0, "components": ["result"]},
            "ignored": {"after_step": 0, "components": ["result"]}
        }
    }))
    .unwrap();
    let extra_id = extra.scenario_id.clone();

    let mut doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "req": {
                "category": "new-requirement",
                "selector": {"scenario": extra_id, "path": "added:$"},
                "expected": {"result": {"ok": 77}}
            },
            "ign": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    doc["new_requirement_scenarios"] = json!([extra.to_json()]);
    let id = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&id);

    // 1. Before passing the gate, both comparisons evaluate the baseline-free contract.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 88}})).unwrap(),
    );
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "ignored".into()),
        Observation::from_json(&json!({"result": {"ok": "ignored-val"}})).unwrap(),
    );
    let compare = h.kernel.compare(UnitRequest { unit: UNIT.into() }).unwrap();
    assert!(compare.baseline_digest.is_none());
    assert!(compare.contract_digest.is_some());
    assert!(!compare.comparison.no_mismatch());
    assert_eq!(h.agent_status().status, UnitStatus::Discovered);

    // 2. Target meets requirement -> gate passes and unit transitions Discovered -> Verified.
    h.extra_target.borrow_mut().insert(
        (extra_id.clone(), "added".into()),
        Observation::from_json(&json!({"result": {"ok": 77}})).unwrap(),
    );
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert!(gate.event.baseline_digest.is_none());
    assert!(gate.event.original_revision.is_none());
    assert!(gate.event.contract_digest.is_some());
    assert_eq!(gate.event.counts["meets-requirement"], 1);
    assert_eq!(gate.event.counts["excluded"], 1);
    let object = report_object(&h, &gate.event);
    assert!(
        validator.is_valid(&object),
        "{:?}",
        validator.iter_errors(&object).collect::<Vec<_>>()
    );
    assert_eq!(
        object["kernel_checks"]["baseline_reproduction"],
        "not-applicable"
    );
    assert!(object.get("original_observations_digest").is_none());
    assert!(object["bound"].get("baseline-set").is_none());
    assert_eq!(h.status().status, UnitStatus::Verified);

    // 3. Changing target revision invalidates Verified back to Discovered.
    h.target_revision.set(2);
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("target revision changed since gate"))
    );

    // 4. Excluded alone on a zero-baseline scenario is refused at proposal time.
    let mut vacuous_h = Harness::new();
    let mut vacuous_doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({
            "ign_added": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "added:$"}
            },
            "ign_ignored": {
                "category": "excluded",
                "selector": {"scenario": extra_id, "path": "ignored:$"}
            }
        }),
    ))
    .unwrap();
    vacuous_doc["new_requirement_scenarios"] = json!([extra.to_json()]);
    assert_eq!(
        vacuous_h
            .propose_contract(&vacuous_doc.to_string())
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // 5. After history recovery, baseline-free verification is refused (missing baseline is not absent).
    h.store.0.borrow_mut().log.pop();
    h.kernel.recover(reviewed(&h.store)).unwrap();
    h.kernel.discover().unwrap();
    let id2 = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&id2);
    let post_recovery_gate = h.gate();
    assert!(!post_recovery_gate.event.passed);
    assert!(
        post_recovery_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("recovery"))
    );
    assert_eq!(h.status().status, UnitStatus::Discovered);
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

#[test]
fn unsupported_source_unit_is_skipped_on_bulk_record_and_refused_on_explicit_ops() {
    let store = MemoryStore::default();
    let original = Rc::new(RefCell::new(original_values()));
    let target_values = Rc::new(RefCell::new(original_values()));
    let mut kernel = Kernel::new(
        Box::new(FakeOriginal {
            revision: Rc::new(Cell::new(1)),
            values: original,
            rejected: Rc::new(RefCell::new(None)),
            received: Rc::new(RefCell::new(None)),
            scenario_change: Rc::new(Cell::new(ScenarioChange::None)),
            prerequisites: Rc::new(RefCell::new(BTreeMap::new())),
        }),
        Box::new(Target {
            default_policy: Rc::default(),
            prepare_fails: Rc::new(Cell::new(false)),
            prepare_calls: Rc::new(Cell::new(0)),
            revision: Rc::new(Cell::new(1)),
            values: target_values,
            extra_target: Rc::new(RefCell::new(BTreeMap::new())),
            target_reply: Rc::new(RefCell::new(TargetReply::Values)),
            run_calls: Rc::new(RefCell::new(Vec::new())),
            checkers: Rc::new(RefCell::new(Vec::new())),
            checkers_error: Rc::new(RefCell::new(None)),
            check_requests: Rc::new(RefCell::new(Vec::new())),
            run_check: Rc::new(RefCell::new(None)),
            default_compare: Rc::new(Cell::new(None)),
            prerequisites: Rc::new(RefCell::new(Ok(BTreeMap::new()))),
        }),
        Box::new(BuiltinComparator),
        Box::new(store),
        Box::new(|| AT.to_owned()),
    );

    // Pin session to "other-src" while FakeOriginal discovers UNIT with source "original".
    kernel
        .init(InitRequest {
            manifest_name: Some("test".into()),
            manifest: None,
            source: Some("other-src".into()),
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: false,
            initial_snapshot: None,
        })
        .unwrap();
    kernel.discover().unwrap();

    let status = kernel.status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status.units.len(), 1);
    assert_eq!(status.units[0].status, UnitStatus::NotSupported);
    assert_eq!(status.units[0].source, "original");
    assert!(
        status.units[0].reasons[0].contains("session is pinned to source `other-src`"),
        "{:?}",
        status.units[0].reasons
    );

    // Bulk record skips unsupported units.
    let bulk = kernel.record(RecordRequest { units: None }).unwrap();
    assert!(bulk.recorded.is_empty());
    assert!(bulk.pending.is_empty());

    // Explicit operations return UnsupportedSource.
    assert_eq!(
        kernel
            .record(RecordRequest {
                units: Some(vec![UNIT.into()])
            })
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.gate(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.compare(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.baseline(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );

    // Agent status reports NotSupported with reason, and agent-restricted compare runs nothing.
    let agent_states = kernel.agent_status(StatusRequest { unit: None }).unwrap();
    assert_eq!(agent_states[0].status, UnitStatus::NotSupported);
    assert!(!agent_states[0].reasons.is_empty());
    kernel.restrict_to_agent();
    assert_eq!(
        kernel.compare(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
}

#[test]
fn record_binds_source_prerequisite_stdout_into_the_baseline_digest() {
    let baseline = |prerequisites: &[(&str, &str)]| {
        let mut h = Harness::new();
        *h.original_prerequisites.borrow_mut() = prerequisites
            .iter()
            .map(|(name, stdout)| {
                (
                    (*name).to_owned(),
                    ata_types::sides::PrerequisiteResult {
                        stdout: (*stdout).to_owned(),
                        ruled: false,
                    },
                )
            })
            .collect();
        let digest = h.record().recorded.remove(0).baseline_digest;
        let text = h.store.0.borrow().objects[&digest].clone();
        (
            digest,
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        )
    };
    let (none_digest, none) = baseline(&[]);
    assert!(none.get("required_commands").is_none());
    let (old_digest, old) = baseline(&[("python", "Python 3.12.1")]);
    assert_eq!(
        old["required_commands"],
        json!({"python": {"stdout": "Python 3.12.1"}})
    );
    let (new_digest, _) = baseline(&[("python", "Python 3.13.0")]);
    assert_ne!(old_digest, none_digest);
    assert_ne!(old_digest, new_digest);
}
