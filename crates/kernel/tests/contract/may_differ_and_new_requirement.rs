//! `may_differ` and `new_requirement` contract assertions.

use ata_types::api::*;
use ata_types::json::serde_json;
use ata_types::json::serde_json::json;
use ata_types::scenario::{Observation, Scenario};

use crate::harness::*;
use crate::scripted_sides::*;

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
    let gate = h.gate();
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
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = gate.comparison.unwrap();
    assert_eq!(statuses(&report, "added"), ["missing"]);
    assert!(report.no_mismatch());

    // 4. Proposing `new-requirement` before `record`, then recording a baseline that includes
    // the same scenario, must fail at gate `bindings` rather than silently overriding baseline.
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
    let gate = conflict_h.gate();
    assert!(!gate.event.passed);
    let obj = report_object(&conflict_h, &gate.event);
    assert_eq!(obj["kernel_checks"]["bindings"], "fail");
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

    // 1. Before passing the gate, compare and agent_snapshot evaluate the baseline-free contract.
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
    let snap = h
        .kernel
        .agent_snapshot(UnitRequest { unit: UNIT.into() })
        .unwrap();
    assert_eq!(snap.state.status, UnitStatus::Discovered);
    assert!(snap.comparison.is_some());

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
    h.kernel.recover().unwrap();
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
