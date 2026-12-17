//! Configured checks run by the target side during verification.

use ata_types::json::serde_json;
use ata_types::json::serde_json::json;
use ata_types::json::{canonical_json, digest};
use ata_types::sides::{ComponentIdentity, EvidenceItem, EvidenceStatus, SideError};

use crate::harness::*;
use crate::hidden_secrecy::*;
use crate::scripted_sides::*;

#[test]
fn configured_checks_verification_and_negative_controls() {
    let validator = evidence_validator();
    let checker_id = ComponentIdentity {
        name: "ext-diff".into(),
        version: "1.0.0".into(),
        digest: digest("ext-diff-binary"),
    };

    let make_policy = |revision: u64, hidden: u64, bound: serde_json::Value| {
        policy_doc(
            revision,
            hidden,
            json!({
                "diff-check": {
                    "kind": "differential",
                    "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                    "scenarios": "selection",
                    "bound": bound
                }
            }),
        )
    };

    // 1. Passing check with hidden > 0: checker receives ALL eligible_ids, item stamped & redacted.
    let mut h = Harness::new();
    let baseline_digest = h.record().recorded.remove(0).baseline_digest;
    *h.checkers.borrow_mut() = vec![checker_id.clone()];
    let p1 = h
        .propose_policy(&make_policy(
            1,
            1,
            json!(["policy", "baseline-set", "prepared.target"]),
        ))
        .unwrap();
    h.approve(&p1);
    let prepared_digest = digest("prepared-target");
    {
        let checker = checker_id.clone();
        let prep = prepared_digest.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let mut bound = req.kernel_bound.clone();
            bound.insert("prepared.target".into(), prep.clone());
            // Chatty checker claim mentions every scenario id (including hidden!).
            let claim = format!("verified scenarios {}", req.scenario_ids.join(", "));
            Ok(EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim,
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Pass,
            })
        }));
    }
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let req = h.check_requests.borrow()[0].clone();
    let mut expected_ids = vec![multi_id(), single_id()];
    expected_ids.sort();
    assert_eq!(
        req.scenario_ids, expected_ids,
        "checker must receive full selection, never arm membership"
    );
    let report_json = public_report_json(&h, &gate.event);
    assert!(validator.is_valid(&report_json));
    assert_eq!(report_json["items"].as_array().unwrap().len(), 1);
    assert_eq!(report_json["items"][0]["check"], "diff-check");
    assert_eq!(report_json["items"][0]["status"], "pass");
    assert_eq!(report_json["items"][0]["claim"], "configured check passed");
    let bundle = h.private_bundle(&gate.event);
    assert!(
        bundle["full_report"]["items"][0]["claim"]
            .as_str()
            .unwrap()
            .contains(&expected_ids[0])
    );
    assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[]);

    // 2. Failing check (EvidenceStatus::Fail) fails gate even when behavioral points match 100%,
    //    and redacts chatty claim in both public items and GateEvent.reasons.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        *h.checkers.borrow_mut() = vec![checker_id.clone()];
        let p1 = h
            .propose_policy(&make_policy(
                1,
                1,
                json!(["policy", "baseline-set", "prepared.target"]),
            ))
            .unwrap();
        h.approve(&p1);
        let checker = checker_id.clone();
        let prep = prepared_digest.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let mut bound = req.kernel_bound.clone();
            bound.insert("prepared.target".into(), prep.clone());
            Ok(EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim: format!("failed on secret-claim-99 {}", req.scenario_ids[0]),
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Fail,
            })
        }));
        let fail_gate = h.gate();
        assert!(!fail_gate.event.passed);
        assert_eq!(fail_gate.event.counts["match"], 4);
        assert!(
            fail_gate
                .event
                .reasons
                .iter()
                .any(|r| r == "check \"diff-check\" failed")
        );
        let fail_report = public_report_json(&h, &fail_gate.event);
        assert!(validator.is_valid(&fail_report));
        assert_eq!(fail_report["items"][0]["status"], "fail");
        assert_eq!(fail_report["items"][0]["claim"], "configured check failed");
        let bundle = h.private_bundle(&fail_gate.event);
        assert!(
            bundle["full_report"]["items"][0]["claim"]
                .as_str()
                .unwrap()
                .contains("secret-claim-99")
        );
        assert_zero_hidden_leak(
            &mut h,
            &baseline_digest,
            None,
            &fail_gate,
            &["secret-claim-99"],
        );
    }

    // 3. run_check Err fails gate and records redacted not-run item.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        *h.checkers.borrow_mut() = vec![checker_id.clone()];
        let p1 = h
            .propose_policy(&make_policy(
                1,
                1,
                json!(["policy", "baseline-set", "prepared.target"]),
            ))
            .unwrap();
        h.approve(&p1);
        *h.run_check.borrow_mut() = Some(Box::new(|req| {
            Err(SideError {
                message: format!("crashed on {}", req.scenario_ids[0]),
            })
        }));
        let err_gate = h.gate();
        assert!(!err_gate.event.passed);
        let err_report = public_report_json(&h, &err_gate.event);
        assert!(validator.is_valid(&err_report));
        assert_eq!(err_report["items"][0]["status"], "not-run");
        assert_eq!(err_report["items"][0]["claim"], "configured check not run");
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &err_gate, &["crashed on"]);
    }

    // 4. target.prepare failing emits not-run item when checker exists.
    h.prepare_fails.set(true);
    let prep_fail_gate = h.gate();
    assert!(!prep_fail_gate.event.passed);
    let prep_fail_report = public_report_json(&h, &prep_fail_gate.event);
    assert!(validator.is_valid(&prep_fail_report));
    assert_eq!(prep_fail_report["items"][0]["status"], "not-run");
    assert_eq!(
        prep_fail_report["items"][0]["claim"],
        "configured check not run"
    );
    h.prepare_fails.set(false);

    // 5. Passing differential check NEVER clears a behavioral mismatch, and is still recorded!
    {
        let checker = checker_id.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let bound = req
                .bound_keys
                .iter()
                .filter_map(|k| req.kernel_bound.get(k).map(|v| (k.clone(), v.clone())))
                .collect();
            Ok(EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim: "differential passed".into(),
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Pass,
            })
        }));
    }
    let p2 = h
        .propose_policy(&make_policy(2, 0, json!(["policy", "baseline-set"])))
        .unwrap();
    h.approve(&p2);
    h.set_target("pong", 999, "bad");
    let mismatch_gate = h.gate();
    assert!(!mismatch_gate.event.passed);
    let mismatch_report = public_report_json(&h, &mismatch_gate.event);
    assert!(validator.is_valid(&mismatch_report));
    assert_eq!(mismatch_report["items"][0]["status"], "pass");
    assert!(
        mismatch_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("mismatches"))
    );
    *h.target_values.borrow_mut() = original_values();

    // 6. Passing differential check NEVER satisfies non-vacuity when all points are excluded.
    let oos_contract = contract(
        1,
        json!({
            "skip-created": {"category": "excluded", "selector": {"path": "created:$"}},
            "skip-rejected": {"category": "excluded", "selector": {"path": "rejected:$"}},
            "skip-still": {"category": "excluded", "selector": {"path": "still:$"}},
            "skip-pong": {"category": "excluded", "selector": {"path": "pong:$"}}
        }),
    );
    let c_oos = h.propose_contract(&oos_contract).unwrap();
    h.approve(&c_oos);
    let vacuous_gate = h.gate();
    assert!(!vacuous_gate.event.passed);
    assert!(
        vacuous_gate
            .event
            .reasons
            .iter()
            .any(|r| r == "the report evaluates no behavioral assertion")
    );
    let vacuous_report = public_report_json(&h, &vacuous_gate.event);
    assert!(validator.is_valid(&vacuous_report));
    assert_eq!(vacuous_report["items"][0]["status"], "pass");

    // 7. Tampered / relabeled EvidenceItems are rejected.
    let tampered_cases: [fn(&mut EvidenceItem); 9] = [
        |item| item.check = Some("other-check".into()),
        |item| item.check = None,
        |item| item.kind = "x-other".into(),
        |item| item.checker.digest = digest("tampered-checker"),
        |item| item.scenarios_digest = digest("tampered-scenarios"),
        |item| {
            item.bound
                .insert("policy".into(), digest("wrong-policy-digest"));
        },
        |item| {
            item.bound.remove("baseline-set");
        },
        |item| {
            item.bound
                .insert("contract".into(), digest("extra-bound-key"));
        },
        |item| item.claim.clear(),
    ];
    for tamper in tampered_cases {
        let checker = checker_id.clone();
        *h.run_check.borrow_mut() = Some(Box::new(move |req| {
            let bound = req
                .bound_keys
                .iter()
                .filter_map(|k| req.kernel_bound.get(k).map(|v| (k.clone(), v.clone())))
                .collect();
            let mut item = EvidenceItem {
                schema: "urn:ata-protocol:schema:evidence:1".into(),
                check: Some(req.check.clone()),
                kind: req.kind.clone(),
                claim: "ok".into(),
                scenarios_digest: digest(canonical_json(&json!(req.scenario_ids)).unwrap()),
                checker: checker.clone(),
                bound,
                status: EvidenceStatus::Pass,
            };
            tamper(&mut item);
            Ok(item)
        }));
        let tampered_gate = h.gate();
        assert!(!tampered_gate.event.passed);
        assert!(
            tampered_gate
                .event
                .reasons
                .iter()
                .any(|r| r.contains("returned invalid or mismatched evidence item")),
            "{:?}",
            tampered_gate.event.reasons
        );
    }

    // 8. Unknown checker in policy.checks fails gate.
    h.checkers.borrow_mut().clear();
    let unknown_checker_gate = h.gate();
    assert!(!unknown_checker_gate.event.passed);
    assert!(
        unknown_checker_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("unknown checker"))
    );

    // 9. A checker whose identity changed after approval is never run and fails the gate.
    *h.checkers.borrow_mut() = vec![ComponentIdentity {
        digest: digest("always-pass-binary"),
        ..checker_id.clone()
    }];
    h.check_requests.borrow_mut().clear();
    let swapped_gate = h.gate();
    assert!(!swapped_gate.event.passed);
    assert!(
        swapped_gate.event.reasons.iter().any(|r| r
            == &format!(
                "check \"diff-check\" pins checker \"ext-diff\" at {}, but the target declares {}",
                checker_id.digest,
                digest("always-pass-binary")
            )),
        "{:?}",
        swapped_gate.event.reasons
    );
    assert!(h.check_requests.borrow().is_empty());
}
