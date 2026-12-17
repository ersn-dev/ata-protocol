//! Replay and reproduction of recorded scenarios, and the exclusions that relax them.

use ata_types::api::*;
use ata_types::json::serde_json;
use ata_types::json::serde_json::json;
use ata_types::scenario::PointObservation;

use crate::harness::*;
use crate::scripted_sides::*;

#[test]
fn replay_uses_canonical_scenario_bodies_and_checks_their_ids() {
    let mut h = Harness::new();
    h.scenario_change.set(ScenarioChange::NumberSpelling);
    h.record();
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
}

#[test]
fn reproduction_refuses_a_changed_scenario_body_with_the_old_id() {
    let mut h = Harness::new();
    h.record();
    h.scenario_change.set(ScenarioChange::InputWithoutNewId);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|reason| reason.contains("does not match its body digest"))
    );
}

#[test]
fn reproduction_compares_the_same_received_record_it_publishes() {
    let mut h = Harness::new();
    h.record();
    let received = json!({
        "schema": ata_types::scenario::SCHEMA,
        "scenario_id": multi_id(),
        "point": "rejected",
        "observation": observation(500, "drifted").to_json()
    });
    let mut record = PointObservation::from_json(&received, true).unwrap();
    record.observation = observation(500, "req-2");
    *h.original_received.borrow_mut() = Some(record);
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = report_object(&h, &gate.event);
    assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
    let address = report["original_observations_digest"].as_str().unwrap();
    let records: Vec<serde_json::Value> =
        serde_json::from_str(&h.store.0.borrow().objects[address]).unwrap();
    assert_eq!(records.last().unwrap(), &received);
}

#[test]
fn replay_artifacts_retain_both_wire_envelopes_and_normalize_values() {
    let mut h = Harness::new();
    h.record();
    let received = json!({
        "schema": ata_types::scenario::SCHEMA,
        "scenario_id": multi_id(),
        "point": "rejected",
        "observation": {"result": {"ok": {"$map": [[{"$string": "status"}, {"$int": "500"}], ["id", "req-2"]]}, "x-result": {"$int":"007"}}},
        "x-record": {"producer": "driver"}
    });
    *h.original_received.borrow_mut() = Some(PointObservation::from_json(&received, true).unwrap());
    let mut target_reply = received.clone();
    target_reply["x-record"]["producer"] = json!("target-driver");
    *h.target_reply.borrow_mut() =
        TargetReply::WireRecord(PointObservation::from_json(&target_reply, true).unwrap());
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let report = report_object(&h, &gate.event);
    let original_address = report["original_observations_digest"].as_str().unwrap();
    let target_address = report["target_observations_digest"].as_str().unwrap();
    let store = h.store.0.borrow();
    for (address, mut expected) in [(original_address, received), (target_address, target_reply)] {
        let records: Vec<serde_json::Value> =
            serde_json::from_str(&store.objects[address]).unwrap();
        assert_eq!(
            records
                .iter()
                .map(|r| r["point"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["created", "still", "pong", "rejected"]
        );
        expected["observation"]["result"]["ok"]["$map"][0] = json!(["status", 500]);
        assert_eq!(records.last().unwrap(), &expected);
    }
    drop(store);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn only_an_approved_exclusion_relaxes_reproduction() {
    for (category, expected) in [
        (None, false),
        (Some("must-change"), false),
        (Some("excluded"), true),
    ] {
        let mut h = Harness::new();
        let baseline = h.record().recorded[0].baseline_digest.clone();
        if let Some(category) = category {
            let mut rule = json!({
                "category": category,
                "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
            });
            if category == "must-change" {
                rule["expected"] = json!({"result": {"ok": {"$map": [["id", "target-2"]]}}});
            }
            let rules = json!({"request-id": rule});
            let id = h.propose_contract(&contract(1, rules)).unwrap();
            h.approve(&id);
            h.set_target("rejected", 500, "target-2");
            let initial = h.gate();
            assert!(initial.event.passed);
            assert_eq!(
                statuses(&initial.comparison.unwrap(), "rejected")[0],
                if category == "must-change" {
                    "meets-new-expectation"
                } else {
                    "excluded"
                }
            );
        }
        h.original
            .borrow_mut()
            .insert("rejected".into(), (500, "req-9".into()));
        let gate = h.gate();
        assert_eq!(
            gate.event.passed, expected,
            "{category:?}: {:?}",
            gate.event.reasons
        );
        let signed = report_object(&h, &gate.event);
        assert_eq!(
            signed["kernel_checks"]["baseline_reproduction"],
            if expected { "pass" } else { "fail" }
        );
        assert_eq!(
            gate.event.baseline_digest.as_deref(),
            Some(baseline.as_str())
        );
        let replay_address = signed["original_observations_digest"].as_str().unwrap();
        let mut store = h.store.0.borrow_mut();
        let replay: serde_json::Value =
            serde_json::from_str(&store.objects[replay_address]).unwrap();
        let recorded: serde_json::Value = serde_json::from_str(&store.objects[&baseline]).unwrap();
        let field = |records: &serde_json::Value| {
            records[1]["observation"]["result"]["ok"]["$map"][1][1].clone()
        };
        assert_eq!(field(&replay), "req-9");
        assert_eq!(field(&recorded["observations"]), "req-2");
        if expected {
            store.objects.remove(replay_address);
            drop(store);
            assert_eq!(h.status().status, UnitStatus::Recorded);
        } else {
            assert!(gate.event.observations_digest.is_none());
        }
    }
}

#[test]
fn an_exclusion_ambiguous_on_either_original_side_grants_nothing() {
    for ambiguous_baseline in [false, true] {
        let mut h = Harness::new();
        if ambiguous_baseline {
            *h.original_rejected.borrow_mut() = Some(ambiguous_status());
        }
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
        *h.original_rejected.borrow_mut() = (!ambiguous_baseline).then(ambiguous_status);
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report = report_object(&h, &gate.event);
        assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
        assert!(
            report["warnings"][0]
                .as_str()
                .unwrap()
                .contains("does not resolve uniquely")
        );
        assert!(gate.event.observations_digest.is_none());
    }
}

#[test]
fn an_unresolved_exclusion_is_listed_on_the_signed_arm() {
    let mut h = Harness::new();
    h.record();
    let id = h
        .propose_contract(&contract(
            1,
            json!({"unused": {
                "category": "excluded",
                "selector": {"path": "rejected:$.result.ok{\"absent\"}"}
            }}),
        ))
        .unwrap();
    h.approve(&id);
    let gate = h.gate();
    assert!(gate.event.passed);
    let report = report_object(&h, &gate.event);
    assert_eq!(report["arms"][0]["unapplied"], json!(["unused"]));
    assert_eq!(statuses(&gate.comparison.unwrap(), "rejected"), ["match"]);
}
