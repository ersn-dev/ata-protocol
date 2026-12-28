//! Gate flow: completeness, exclusions, signed evidence reports, and configured checkers.

mod cache_and_layers;
mod hidden;
mod replay;
mod sealed;
mod sealed_batches;

use crate::*;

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
fn completeness_failures_are_missing_not_mismatches() {
    let mut h = Harness::new();
    h.record();
    for (target_reply, expected) in [
        (TargetReply::Drop("still"), vec!["missing"]),
        (TargetReply::Fail, vec!["missing"]),
        (TargetReply::Crash, vec!["not-run"]),
    ] {
        *h.target_reply.borrow_mut() = target_reply;
        let gate = h.gate_again();
        assert!(!gate.event.passed);
        let report = gate.comparison.unwrap();
        assert_eq!(statuses(&report, "still"), expected);
        assert!(report.no_mismatch());
    }
    // The only point of a scenario silently omitted from a valid reply is missing.
    *h.target_reply.borrow_mut() = TargetReply::Drop("pong");
    let omitted = h.gate_again();
    assert!(!omitted.event.passed);
    let omitted = omitted.comparison.unwrap();
    assert_eq!(statuses(&omitted, "pong"), ["missing"]);
    assert_eq!(statuses(&omitted, "rejected"), ["match"]);
    assert!(omitted.no_mismatch());
    *h.target_reply.borrow_mut() = TargetReply::Duplicate;
    let gate = h.gate_again();
    assert!(!gate.event.passed);
    assert_eq!(gate.comparison.unwrap().unexpected.len(), 1);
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

fn single_id() -> String {
    scenarios()[1].scenario_id.clone()
}

fn public_report_json(h: &Harness, gate: &GateEvent) -> serde_json::Value {
    let digest_str = gate.report_digest.as_deref().unwrap();
    let raw = h.store.0.borrow().objects.get(digest_str).unwrap().clone();
    serde_json::from_str(&raw).unwrap()
}

fn assert_zero_hidden_leak(
    h: &mut Harness,
    baseline_digest: &str,
    contract_digest: Option<&str>,
    gate_resp: &GateResponse,
    secret_needles: &[&str],
) {
    let report_digest = gate_resp.event.report_digest.as_deref().unwrap();
    let private_key = format!("gate-{}", &report_digest[7..]);
    let bundle = h.private_bundle(&gate_resp.event);
    let hidden_ids: Vec<String> = bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(!hidden_ids.is_empty());

    let mut forbidden: Vec<String> = hidden_ids;
    forbidden.extend(secret_needles.iter().map(|s| (*s).to_owned()));
    forbidden.push(private_key.clone());

    let data = h.store.0.borrow();
    for (obj_digest, text) in &data.objects {
        if obj_digest == baseline_digest || contract_digest == Some(obj_digest.as_str()) {
            continue;
        }
        for needle in &forbidden {
            assert!(
                !text.contains(needle),
                "public object {obj_digest} leaked {needle:?}: {text}"
            );
        }
    }
    for entry in &data.log {
        let line = entry.to_canonical();
        for needle in &forbidden {
            assert!(
                !line.contains(needle),
                "log entry {} leaked {needle:?}: {line}",
                entry.seq
            );
        }
    }
    drop(data);

    let gate_resp_text = format!(
        "{:?} {:?}",
        gate_resp.event,
        gate_resp.comparison.as_ref().map(|r| r.to_json())
    );
    for needle in &forbidden {
        assert!(
            !gate_resp_text.contains(needle),
            "GateResponse leaked {needle:?}: {gate_resp_text}"
        );
    }

    let agent_st = format!("{:?}", h.agent_status());
    for needle in &forbidden {
        assert!(
            !agent_st.contains(needle),
            "agent_status leaked {needle:?}: {agent_st}"
        );
    }

    let agent_ver = h.agent_kernel().compare(request()).unwrap().comparison;
    let ver_text = agent_ver.to_json().to_string();
    for needle in &forbidden {
        assert!(
            !ver_text.contains(needle),
            "agent compare leaked {needle:?}: {ver_text}"
        );
    }
}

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
    let prep_fail_gate = h.gate_again();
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
        let tampered_gate = h.gate_again();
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
    let unknown_checker_gate = h.gate_again();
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
    let swapped_gate = h.gate_again();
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
    let report = report_object(&h, &swapped_gate.event);
    assert_eq!(report["items"][0]["check"], "diff-check", "{report}");
    assert_eq!(report["items"][0]["status"], "not-run", "{report}");
    assert!(h.check_requests.borrow().is_empty());
}

#[test]
fn a_failed_target_prerequisite_publishes_a_failed_gate_naming_it() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    *h.target_prerequisites.borrow_mut() =
        Err("required command \"cargo\" was not found on the driver search path".into());
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(
        gate.event.reasons.iter().any(|r| r.contains("\"cargo\"")),
        "{:?}",
        gate.event.reasons
    );
    assert_eq!(h.prepare_calls.get(), 0, "prepare must not run");
    let comparison = gate.comparison.unwrap();
    assert!(
        comparison
            .points
            .iter()
            .all(|p| p.verdict().as_str() == "not-run")
    );
    let object = report_object(&h, &gate.event);
    assert!(object.get("required_commands").is_none());
    assert!(validator.is_valid(&object));
}

#[test]
fn the_gate_report_records_target_prerequisite_results_only_when_declared() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();
    let empty = h.gate().event;
    assert!(empty.passed, "{:?}", empty.reasons);
    assert!(report_object(&h, &empty).get("required_commands").is_none());
    *h.target_prerequisites.borrow_mut() = Ok(BTreeMap::from([(
        "cargo".to_owned(),
        "cargo 1.90.0".to_owned(),
    )]));
    let declared = h.gate_again().event;
    assert!(declared.passed, "{:?}", declared.reasons);
    let object = report_object(&h, &declared);
    assert_eq!(
        object["required_commands"],
        json!({"cargo": {"stdout": "cargo 1.90.0"}})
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
fn a_gate_that_stops_early_reports_its_configured_checks_as_not_run() {
    let mut h = Harness::new();
    h.record();
    *h.checkers.borrow_mut() = vec![ComponentIdentity {
        name: "ext-diff".into(),
        version: "1.0.0".into(),
        digest: digest("ext-diff-binary"),
    }];
    // More hidden inputs than the unit has: the gate stops before the target is prepared.
    let proposal = h
        .propose_policy(&policy_doc(
            1,
            3,
            json!({"diff-check": {
                "kind": "differential",
                "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                "scenarios": "selection",
                "bound": ["policy"]
            }}),
        ))
        .unwrap();
    h.approve(&proposal);
    let gate = h.gate();
    assert!(!gate.event.passed);
    let report = public_report_json(&h, &gate.event);
    assert!(evidence_validator().is_valid(&report));
    assert_eq!(report["items"][0]["check"], "diff-check");
    assert_eq!(report["items"][0]["status"], "not-run");
    assert!(h.check_requests.borrow().is_empty());
}

#[test]
fn a_gate_without_a_copy_scan_records_that_none_ran() {
    let mut h = Harness::new();
    h.record();
    let gate = h.gate();
    let report = public_report_json(&h, &gate.event);
    assert!(evidence_validator().is_valid(&report));
    assert_eq!(
        report["independence"]["copy_scan"],
        json!({"status": "not-run"})
    );
}
