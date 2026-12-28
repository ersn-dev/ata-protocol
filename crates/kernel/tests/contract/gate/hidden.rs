//! Hidden partition: uniform draws, persistence across gates, and zero leakage of hidden
//! scenarios through reports, warnings and errors.

use super::*;
use ata_types::policy::ToolPolicyDefaults;

fn approve_policy(h: &mut Harness, revision: u64, hidden: u64) {
    let proposal = h
        .propose_policy(&policy_doc(revision, hidden, json!({})))
        .unwrap();
    h.approve(&proposal);
}

/// A recorded unit whose random draws differ from those of any other `seed`.
fn recorded(seed: u64) -> Harness {
    let mut h = Harness::new();
    h.store.0.borrow_mut().rng_counter = seed * 1000;
    h.record();
    h
}

fn hidden_ids(bundle: &serde_json::Value) -> Vec<String> {
    bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

fn partition_keys(h: &Harness) -> Vec<String> {
    h.store
        .0
        .borrow()
        .private
        .keys()
        .filter(|key| key.starts_with("hidden-"))
        .cloned()
        .collect()
}

fn x_scenario(input: i64) -> Scenario {
    Scenario::from_body(json!({
        "steps": [{"action": "ping", "input": input}],
        "points": {"pong": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap()
}

#[test]
fn hidden_partitioning_uniformity_multipoint_all_and_unsatisfiable() {
    let validator = evidence_validator();
    let mut h = Harness::new();
    h.record();

    // 1. Unsatisfiable hidden > eligible scenarios fails before target.prepare.
    let p_unsat = h.propose_policy(&policy_doc(1, 3, json!({}))).unwrap();
    h.approve(&p_unsat);
    h.prepare_calls.set(0);
    let unsat_gate = h.gate();
    assert!(!unsat_gate.event.passed);
    assert_eq!(h.prepare_calls.get(), 0);
    assert!(h.store.0.borrow().private.is_empty());
    let unsat_report = public_report_json(&h, &unsat_gate.event);
    assert!(validator.is_valid(&unsat_report));
    assert_eq!(unsat_report["kernel_checks"]["bindings"], "fail");
    assert!(
        unsat_gate
            .event
            .reasons
            .iter()
            .any(|r| r.contains("hidden"))
    );

    // 2. Explicit check scenario not eligible in scope fails bindings before target.prepare.
    let missing_id = digest("not in scope");
    let p_missing_scen = h
        .propose_policy(&policy_doc(
            2,
            0,
            json!({
                "bad": {
                    "kind": "differential",
                    "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                    "scenarios": [missing_id],
                    "bound": ["policy"]
                }
            }),
        ))
        .unwrap();
    h.approve(&p_missing_scen);
    h.prepare_calls.set(0);
    let bad_scen_gate = h.gate();
    assert!(!bad_scen_gate.event.passed);
    assert_eq!(h.prepare_calls.get(), 0);
    let bad_scen_report = public_report_json(&h, &bad_scen_gate.event);
    assert!(validator.is_valid(&bad_scen_report));
    assert_eq!(bad_scen_report["kernel_checks"]["bindings"], "fail");

    // 3. hidden = 1 of 2: single target.run with all scenarios in original order,
    //    multi-point scenario kept in one arm, commitment computed before prepare, random sampling.
    let mut seen_hidden = std::collections::BTreeSet::new();
    for seed in 0..8 {
        let mut h = recorded(seed);
        approve_policy(&mut h, 1, 1);
        h.run_calls.borrow_mut().clear();
        let gate = h.gate();
        assert!(gate.event.passed, "{:?}", gate.event.reasons);
        assert_eq!(h.run_calls.borrow().len(), 1);
        assert_eq!(h.run_calls.borrow()[0], vec![multi_id(), single_id()]);

        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_eq!(report_json["independence"]["hidden"]["status"], "used");

        let bundle = h.private_bundle(&gate.event);
        let held_ids = hidden_ids(&bundle);
        assert_eq!(held_ids.len(), 1);
        let expected_commitment = digest(canonical_json(&json!(held_ids)).unwrap());
        assert_eq!(
            report_json["independence"]["hidden"]["commitment_digest"],
            expected_commitment
        );
        assert_eq!(bundle["hidden_commitment"], expected_commitment);

        let visible_report = gate.comparison.as_ref().unwrap();
        let held_arm = &report_json["arms"][1];
        assert_eq!(held_arm["kind"], "hidden");
        assert!(held_arm["points"].as_array().unwrap().is_empty());
        if held_ids[0] == multi_id() {
            assert_eq!(visible_report.points.len(), 1);
            assert_eq!(visible_report.points[0].scenario_id, single_id());
            assert_eq!(held_arm["counts"]["match"], 3);
        } else {
            assert_eq!(visible_report.points.len(), 3);
            assert!(
                visible_report
                    .points
                    .iter()
                    .all(|p| p.scenario_id == multi_id())
            );
            assert_eq!(held_arm["counts"]["match"], 1);
        }
        seen_hidden.insert(held_ids.into_iter().next().unwrap());
        if seen_hidden.len() == 2 {
            break;
        }
    }
    assert_eq!(
        seen_hidden.len(),
        2,
        "either scenario can be the hidden one"
    );

    // 4. hidden == n (2 of 2): passes with empty visible points and empty public observations.
    approve_policy(&mut h, 3, 2);
    let gate_all = h.gate();
    assert!(gate_all.event.passed, "{:?}", gate_all.event.reasons);
    assert!(gate_all.comparison.as_ref().unwrap().points.is_empty());
    assert_eq!(gate_all.event.counts["match"], 4);
    assert_eq!(h.status().status, UnitStatus::Verified);

    let obs_digest = gate_all.event.observations_digest.as_deref().unwrap();
    assert_eq!(h.store.0.borrow().objects[obs_digest], "[]");
    let all_report = public_report_json(&h, &gate_all.event);
    assert!(validator.is_valid(&all_report));
    let orig_digest = all_report["original_observations_digest"].as_str().unwrap();
    assert_eq!(h.store.0.borrow().objects[orig_digest], "[]");
    assert_eq!(all_report["arms"][1]["counts"]["match"], 4);

    // 5. Uniform sampling k=2 from n=4 recorded inputs.
    let mut subsets = std::collections::BTreeSet::new();
    for seed in 0..8 {
        let calc = crate::support::Calc::new(&[1, 2, 3, 4]);
        calc.store.0.borrow_mut().rng_counter = seed * 1000;
        calc.policy(1, json!({"hidden_count": 2}));
        let gate = calc.gate();
        assert!(gate.passed, "{:?}", gate.reasons);
        let visible = calc.agent_sees();
        assert_eq!(visible.len(), 2);
        subsets.insert(visible);
    }
    assert!(subsets.len() > 1);
}

#[test]
fn new_requirements_are_selected_but_never_eligible_for_the_hidden_partition() {
    let mut h = Harness::new();
    h.record();
    let required = x_scenario(10);
    let expected = observation(200, "x-ok");
    h.extra_target.borrow_mut().insert(
        (required.scenario_id.clone(), "pong".into()),
        expected.clone(),
    );
    let mut doc: serde_json::Value = serde_json::from_str(&contract(
        1,
        json!({"required": {
            "category": "new-requirement",
            "selector": {"scenario": required.scenario_id, "path": "pong:$"},
            "expected": expected.to_json()
        }}),
    ))
    .unwrap();
    doc["new_requirement_scenarios"] = json!([required.to_json()]);
    let id = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&id);

    approve_policy(&mut h, 1, 3);
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert_eq!(
        gate.event.reasons,
        ["gate policy requires 3 hidden scenarios, but only 2 are eligible"]
    );
    approve_policy(&mut h, 2, 2);
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    let points = gate.comparison.unwrap().points;
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].scenario_id, required.scenario_id);
}

#[test]
fn hidden_early_abort_sets_not_run_and_keeps_secrecy() {
    let validator = evidence_validator();
    for prepare_fails in [true, false] {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
        h.approve(&p);

        if prepare_fails {
            h.prepare_fails.set(true);
        } else {
            *h.target_reply.borrow_mut() = TargetReply::Crash;
        }

        let gate = h.gate();
        assert!(!gate.event.passed);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_eq!(report_json["independence"]["hidden"]["status"], "not-run");
        assert_eq!(report_json["arms"][1]["kind"], "hidden");
        assert!(
            report_json["arms"][1]["reason"]
                .as_str()
                .is_some_and(|r| !r.is_empty())
        );

        let bundle = h.private_bundle(&gate.event);
        assert!(bundle["full_plan"]["arms"].as_array().unwrap().len() == 2);
        if prepare_fails {
            assert!(bundle["full_target_observations"].is_null());
            h.prepare_fails.set(false);
            // Reset target so agent_compare doesn't hit Crash before checking zero leak
        } else {
            *h.target_reply.borrow_mut() = TargetReply::Values;
        }
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[]);
    }
}

#[test]
fn hidden_secrecy_negative_controls_on_mismatch_missing_failure_and_unapplied() {
    let validator = evidence_validator();

    // 1. Mismatch in hidden arm (hidden == 2 so both scenarios are hidden).
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        let secret_val = "secret-mismatch-val-991";
        *h.target_reply.borrow_mut() =
            TargetReply::Observation("pong", observation(999, secret_val));
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(
            gate.event
                .reasons
                .iter()
                .any(|r| r == "hidden arm failed comparison")
        );
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_eq!(report_json["independence"]["hidden"]["status"], "used");
        assert_eq!(
            report_json["arms"][1]["reason"],
            "hidden arm failed comparison"
        );
        let bundle = h.private_bundle(&gate.event);
        assert!(bundle.to_string().contains(secret_val));
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[secret_val]);
        // agent_gate_response returns safe generic hidden failure reason with zero hidden details.
        let agent_gate_resp =
            ata_kernel::agent_gate_response(&h.agent_kernel().gate(request()).unwrap());
        assert!(!agent_gate_resp.passed);
        assert_eq!(agent_gate_resp.reasons, ["hidden verification failed"]);
        assert!(!format!("{agent_gate_resp:?}").contains(secret_val));
    }

    // 2. Missing point in hidden arm.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        *h.target_reply.borrow_mut() = TargetReply::Drop("rejected");
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(
            gate.event
                .reasons
                .iter()
                .any(|r| r == "hidden observations are incomplete")
        );
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &[]);
    }

    // 3. Failure reported for hidden scenario.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        *h.target_reply.borrow_mut() = TargetReply::Fail;
        let gate = h.gate();
        assert!(!gate.event.passed);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        let bundle = h.private_bundle(&gate.event);
        assert!(bundle.to_string().contains("connection dropped"));
        assert_zero_hidden_leak(
            &mut h,
            &baseline_digest,
            None,
            &gate,
            &["connection dropped"],
        );
    }

    // 4. Unapplied rule & rule warning on hidden scenario stay in private bundle only.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 2, json!({}))).unwrap();
        h.approve(&p);
        let rule_id = "secret-unapplied-rule";
        let c_text = contract(
            1,
            json!({
                rule_id: {
                    "category": "may-differ",
                    "selector": {"scenario": single_id(), "path": "pong:$.result.ok{\"nonexistent\"}"}
                }
            }),
        );
        let c_id = h.propose_contract(&c_text).unwrap();
        h.approve(&c_id);
        let contract_digest = h.status().contract_digest.unwrap();
        let gate = h.gate();
        assert!(gate.event.passed, "{:?}", gate.event.reasons);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        let bundle = h.private_bundle(&gate.event);
        assert_eq!(
            bundle["full_report"]["arms"][1]["unapplied"],
            json!([rule_id])
        );
        // The public report names the rule as part of the contract, not as unapplied.
        let mut undisclosed = report_json.clone();
        undisclosed.as_object_mut().unwrap().remove("decisions");
        assert!(!undisclosed.to_string().contains(rule_id), "{undisclosed}");
        assert_zero_hidden_leak(&mut h, &baseline_digest, Some(&contract_digest), &gate, &[]);
    }
}

#[test]
fn hidden_redacts_non_id_run_errors_and_isolates_wildcard_rule_warnings_and_unapplied() {
    let validator = evidence_validator();

    // 1. target.run error without a 71-char scenario_id is still unconditionally redacted when hidden > 0.
    {
        let mut h = Harness::new();
        let baseline_digest = h.record().recorded.remove(0).baseline_digest;
        let p = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
        h.approve(&p);
        *h.target_reply.borrow_mut() = TargetReply::Crash;
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(gate.event.reasons.iter().any(|r| r == "target.run failed"));
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        let bundle = h.private_bundle(&gate.event);
        assert!(
            bundle["full_report"]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r.as_str().unwrap().contains("driver crashed"))
        );
        *h.target_reply.borrow_mut() = TargetReply::Values;
        assert_zero_hidden_leak(&mut h, &baseline_digest, None, &gate, &["driver crashed"]);
    }

    // 2. Wildcard rule (scenario omitted) targeting pong:$.result.ok{"status"} must NOT leak
    //    into visible warnings or unapplied when single_id() is hidden.
    let mut saw_single_hidden = false;
    for seed in 0..8 {
        let mut h = recorded(seed);
        approve_policy(&mut h, 1, 1);
        let c_id = h
            .propose_contract(&contract(
                1,
                json!({
                    "pong-wild": {
                        "category": "may-differ",
                        "selector": {"path": "pong:$.result.ok{\"status\"}"}
                    }
                }),
            ))
            .unwrap();
        h.approve(&c_id);

        // Duplicate "status" map key (distinguished only by native note) on pong triggers a selector
        // ambiguity warning solely on single_id().
        let dup_obs = Observation::from_json(&json!({
            "result": {"ok": {"$map": [
                ["status", 200],
                [{"$string": "status", "native": "alt"}, 201],
                ["id", "req-1"]
            ]}}
        }))
        .unwrap();
        *h.target_reply.borrow_mut() = TargetReply::Observation("pong", dup_obs);

        let gate = h.gate();
        let bundle = h.private_bundle(&gate.event);
        if hidden_ids(&bundle) != [single_id()] {
            continue;
        }
        saw_single_hidden = true;
        assert!(!gate.event.passed);
        let report_json = public_report_json(&h, &gate.event);
        assert!(validator.is_valid(&report_json));
        assert!(
            report_json["warnings"].as_array().unwrap().is_empty(),
            "wildcard warning on hidden arm must not leak into public warnings: {report_json}"
        );
        assert_eq!(
            report_json["arms"][0]["unapplied"],
            json!(["pong-wild"]),
            "visible arm did not see pong, so pong-wild must stay unapplied on visible arm"
        );
        assert!(
            bundle["full_report"]["arms"][1]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap().contains("pong-wild"))
        );
        // Agent-restricted compare also reports pong-wild in unapplied (matching visible arm only).
        let agent_ver = h.agent_kernel().compare(request()).unwrap().comparison;
        assert_eq!(agent_ver.unapplied, vec!["pong-wild"]);
        break;
    }
    assert!(saw_single_hidden);

    // 3. A corrupted partition record fails closed in agent_compare and gate, and is never
    //    replaced by a new draw.
    {
        let mut h = Harness::new();
        h.record();
        approve_policy(&mut h, 1, 1);
        assert!(h.gate().event.passed);
        let [key] = partition_keys(&h).try_into().unwrap();
        let original: serde_json::Value =
            serde_json::from_str(&h.store.0.borrow().private[&key]).unwrap();

        let mut variants: Vec<serde_json::Value> = [
            json!([]),
            json!(["not-a-digest"]),
            json!([single_id(), single_id()]),
            json!([single_id(), multi_id()]),
            json!([digest("not in scope")]),
            json!("bad-type"),
        ]
        .into_iter()
        .map(|bad_ids| {
            let mut record = original.clone();
            record["hidden_ids"] = bad_ids;
            record
        })
        .collect();
        let mut rebound = original.clone();
        rebound["binding"]["unit"] = json!("other-unit");
        variants.push(rebound);

        let mut agent = h.agent_kernel();
        for record in variants {
            let text = canonical_json(&record).unwrap();
            h.store
                .0
                .borrow_mut()
                .private
                .insert(key.clone(), text.clone());
            assert_eq!(
                agent.compare(request()).unwrap_err().code,
                ErrorCode::InvalidStateFile
            );
            let gate = h.gate_again();
            assert!(!gate.event.passed);
            assert_eq!(
                public_report_json(&h, &gate.event)["kernel_checks"]["bindings"],
                "fail"
            );
            assert_eq!(h.store.0.borrow().private[&key], text);
            assert_eq!(partition_keys(&h), vec![key.clone()]);
        }
    }
}

#[test]
fn hidden_partition_persists_across_gates_until_bound_inputs_change() {
    let mut h = Harness::new();
    h.record();
    approve_policy(&mut h, 1, 1);
    // Before the first gate draws the partition, the agent sees no point at all.
    let mut agent = h.agent_kernel();
    assert!(
        agent
            .compare(request())
            .unwrap()
            .comparison
            .points
            .is_empty()
    );

    let first = h.gate();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    let commitment =
        public_report_json(&h, &first.event)["independence"]["hidden"]["commitment_digest"].clone();
    let [held] = hidden_ids(&h.private_bundle(&first.event))
        .try_into()
        .unwrap();

    // Fail the hidden arm on every later gate: a hidden failure never re-draws.
    let held_point = if held == single_id() {
        "pong"
    } else {
        "created"
    };
    *h.target_reply.borrow_mut() = TargetReply::Observation(held_point, observation(500, "wrong"));
    let mut agent_seen = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let gate = h.gate_again();
        assert!(!gate.event.passed);
        assert!(
            gate.event
                .reasons
                .iter()
                .any(|r| r == "hidden arm failed comparison")
        );
        assert_eq!(
            public_report_json(&h, &gate.event)["independence"]["hidden"]["commitment_digest"],
            commitment
        );
        h.run_calls.borrow_mut().clear();
        let report = agent.compare(request()).unwrap().comparison;
        // The target can print what it is given, so it never gets the hidden one here.
        let ran = h.run_calls.borrow().concat();
        assert!(!ran.is_empty() && !ran.contains(&held), "{ran:?}");
        agent_seen.extend(report.points.iter().map(|p| p.scenario_id.clone()));
    }
    assert!(!agent_seen.is_empty());
    assert!(
        !agent_seen.contains(&held),
        "agent compare views must never cover the hidden scenario"
    );
    assert_eq!(partition_keys(&h).len(), 1);

    // A new policy revision binds new inputs, but what was hidden stays hidden.
    approve_policy(&mut h, 2, 1);
    let gate = h.gate();
    assert_eq!(hidden_ids(&h.private_bundle(&gate.event)), [held]);
    assert_eq!(partition_keys(&h).len(), 1);
}

#[test]
fn a_new_default_hidden_count_of_the_tool_moves_the_partition() {
    let tool_default = |count| ToolPolicyDefaults {
        hidden_count: Some(count),
        ..Default::default()
    };
    let mut h = Harness::new();
    h.record();
    *h.default_policy.borrow_mut() = Some(tool_default(1));
    let first = h.gate();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    let held = hidden_ids(&h.private_bundle(&first.event));

    *h.default_policy.borrow_mut() = Some(tool_default(2));
    // No agent view until a gate has drawn for the new count.
    assert!(
        h.agent_kernel()
            .compare(request())
            .unwrap()
            .comparison
            .points
            .is_empty()
    );
    let second = h.gate_again();
    assert!(second.event.passed, "{:?}", second.event.reasons);
    let both = hidden_ids(&h.private_bundle(&second.event));
    assert_eq!(both.len(), 2);
    assert!(both.contains(&held[0]), "what was hidden stays hidden");
}
