//! Recording flow: added inputs, unchanged and replaced baselines, removals, and what carries
//! over between publications.

use std::collections::BTreeSet;

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::json::{
    canonical_json, digest, parse_strict,
    serde_json::{Value as Json, json},
};
use ata_types::sealed::BaselineKind;
use ata_types::sides::MadeBatch;
use ata_types::state::*;

use crate::support::{
    Calc, RAW_DIAGNOSTIC, UNIT, id, printing_scenario, scenario, sealed_entry, unit,
};
use crate::{AT, reviewed};

fn sealed(n: i64) -> ata_types::sealed::SealedEntry {
    sealed_entry(n, n * 10, BaselineKind::Reproduced)
}

fn refused(result: Result<impl std::fmt::Debug, ApiError>, needles: &[&str]) {
    let err = result.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest, "{err}");
    for needle in needles {
        assert!(err.message.contains(needle), "{needle:?} not in {err}");
    }
}

/// Approve a staged replacement and publish it.
fn replace(h: &Calc) -> RecordedUnit {
    let pending = h.record().pending.remove(0);
    h.decide(&pending.proposal, true).unwrap();
    h.record().recorded.remove(0)
}

fn hidden_commitment(h: &Calc, gate: &GateEvent) -> String {
    h.report_json(gate)["independence"]["hidden"]["commitment_digest"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn last_entry(h: &Calc) -> RecordEntry {
    h.events()
        .into_iter()
        .rev()
        .find_map(|event| match event {
            Event::Record(record) => Some(record.baselines[0].clone()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn an_agent_adds_inputs_three_times_without_a_user() {
    let h = Calc::new(&[1, 2]);
    assert!(h.gate().passed);
    let mut previous = last_entry(&h).baseline_digest;
    for (n, known) in [(3, 0), (4, 1), (5, 2)] {
        h.returns(n, n * 10);
        h.original_runs.borrow_mut().clear();
        // Repeat every input added so far: only the new one runs, twice.
        let inputs: Vec<i64> = (3..=n).collect();
        let added = h.add(&inputs).unwrap();
        assert_eq!((added.added, added.known), (1, known));
        assert_eq!(*h.original_runs.borrow(), [[id(n)], [id(n)]]);
        let entry = last_entry(&h);
        assert_eq!(entry.extends, Some(Some(previous)));
        assert_eq!(entry.approval, None);
        assert_eq!(entry.added, Some(vec![id(n)]));
        previous = entry.baseline_digest;
    }
    assert_eq!(h.baseline(), [1, 2, 3, 4, 5].map(id));
    // An addition is a publication, so the earlier gate is no longer current.
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.reasons, ["baseline changed since gate"]);
    assert!(h.gate().passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    assert!(h.agent_sees().contains(&id(5)));

    // A request with nothing new appends no event and leaves the gate current.
    let events = h.events().len();
    let known = h.add(&[1, 5, 5]).unwrap();
    assert_eq!((known.added, known.known), (0, 3));
    assert_eq!(h.events().len(), events);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn an_addition_is_all_or_nothing_across_units_and_inputs() {
    let h = Calc::new(&[1]);
    h.units.borrow_mut().push("empty".into());
    h.kernel().discover().unwrap();
    let request = |units: &[(&str, &[i64])]| AddInputsRequest {
        units: units
            .iter()
            .map(|(unit, inputs)| UnitInputs {
                unit: (*unit).into(),
                scenarios: inputs.iter().map(|&n| scenario(n)).collect(),
            })
            .collect(),
    };
    let events = h.events().len();
    h.unstable.borrow_mut().insert(id(3));
    let both = request(&[(UNIT, &[2]), ("empty", &[2, 3])]);
    refused(
        h.kernel().add_inputs(both.clone()),
        &["\"empty\"", "different results", &id(3)],
    );
    refused(
        h.kernel()
            .add_inputs(request(&[(UNIT, &[2]), (UNIT, &[4])])),
        &["duplicate", UNIT],
    );
    refused(h.kernel().add_inputs(request(&[(UNIT, &[])])), &[UNIT]);
    assert_eq!(h.events().len(), events);

    h.unstable.borrow_mut().clear();
    let added = h.kernel().add_inputs(both).unwrap().units;
    assert_eq!(added.iter().map(|u| u.added).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(h.events().len(), events + 1, "one event for both units");
}

#[test]
fn an_input_the_original_cannot_run_is_named_without_raw_diagnostics() {
    let h = Calc::new(&[1]);
    h.failing.borrow_mut().insert(id(2));
    let err = h.add(&[2]).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
    assert!(err.message.contains(&id(2)), "{err}");
    assert!(!err.message.contains(RAW_DIAGNOSTIC), "{err}");
    let user = h
        .kernel()
        .add_inputs(AddInputsRequest {
            units: vec![UnitInputs {
                unit: UNIT.into(),
                scenarios: vec![scenario(2)],
            }],
        })
        .unwrap_err();
    assert!(user.message.contains(RAW_DIAGNOSTIC), "{user}");
    assert_eq!(h.baseline(), [id(1)]);
}

#[test]
fn adding_after_a_failed_gate_keeps_the_revealed_failure() {
    let h = Calc::new(&[1]);
    h.returns(10, 100);
    h.target_out.borrow_mut().insert(id(10), -1);
    h.queue(vec![sealed(10)]);
    let failed = h.gate();
    assert!(!failed.passed && failed.revealed_digest.is_some());

    h.add(&[2, 3]).unwrap();
    assert!(h.agent_sees().contains(&id(10)));
    let known = h.add(&[10]).unwrap();
    assert_eq!((known.added, known.known), (0, 1));
    let still = h.gate();
    assert!(!still.passed);
    assert_eq!(still.reasons, ["mismatches outside the approved contract"]);

    h.target_out.borrow_mut().insert(id(10), 100);
    h.bump_target();
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(gate.counts["match"], 4);
}

#[test]
fn adding_neither_redraws_the_hidden_partition_nor_shows_a_hidden_input() {
    let h = Calc::new(&[1, 2, 3, 4]);
    // Added before the first draw, and still visible after it.
    h.add(&[5]).unwrap();
    h.policy(1, json!({"hidden_count": 2}));
    let first = h.gate();
    assert!(first.passed, "{:?}", first.reasons);
    let commitment = hidden_commitment(&h, &first);
    let mut visible = h.agent_sees();
    assert_eq!(visible.len(), 3);
    assert!(visible.contains(&id(5)));

    for n in 6..12 {
        h.add(&[n]).unwrap();
        visible.insert(id(n));
        assert_eq!(h.agent_sees(), visible, "before the next gate");
        let gate = h.gate();
        assert!(gate.passed, "{:?}", gate.reasons);
        assert_eq!(hidden_commitment(&h, &gate), commitment);
    }
    // Naming recorded inputs gets one reply, hidden or not.
    let replies: BTreeSet<_> = (1..=4)
        .map(|n| h.add(&[n]).unwrap())
        .map(|reply| (reply.added, reply.known))
        .collect();
    assert_eq!(replies, BTreeSet::from([(0, 1)]));

    // Removing an added input keeps the partition; removing an eligible one draws it again.
    let added = h.propose_removal(&[11]).unwrap();
    h.decide(&added, true).unwrap();
    visible.remove(&id(11));
    assert_eq!(h.agent_sees(), visible);
    let eligible = h.propose_removal(&[1]).unwrap();
    h.decide(&eligible, true).unwrap();
    assert!(
        h.agent_sees().is_empty(),
        "nothing is drawn for this binding"
    );
    assert!(h.gate().passed);
    // Six added inputs, and one of the three that are still eligible.
    assert_eq!(h.agent_sees().len(), 7);
}

#[test]
fn a_partition_recorded_without_a_count_stays_hidden() {
    let h = Calc::new(&[1, 2, 3]);
    h.policy(1, json!({"hidden_count": 1}));
    let commitment = hidden_commitment(&h, &h.gate());
    let visible = h.agent_sees();
    assert_eq!(visible.len(), 2);
    // The record as an older kernel wrote it.
    let rewrite = |change: &dyn Fn(&mut Json)| {
        for (key, text) in &mut h.store.0.borrow_mut().private {
            if key.starts_with("hidden-") {
                let mut record = parse_strict(text).unwrap();
                change(&mut record);
                *text = canonical_json(&record).unwrap();
            }
        }
    };
    rewrite(&|record| {
        record["binding"].as_object_mut().unwrap().remove("count");
    });
    assert_eq!(h.agent_sees(), visible);
    assert_eq!(hidden_commitment(&h, &h.gate_again()), commitment);

    // With another number of ids than the policy asks for, it is not this partition.
    rewrite(&|record| record["hidden_ids"] = json!([]));
    assert!(h.agent_sees().is_empty());
    assert!(h.gate_again().passed);
    assert_eq!(h.agent_sees().len(), 2);
}

#[test]
fn an_addition_needs_the_recorded_prerequisites_and_keeps_them() {
    let h = Calc::discovered(&[1]);
    h.python("Python 3.12.1", false);
    h.record();
    h.python("Python 3.13.0", false);
    refused(h.add(&[2]), &["\"python\"", "restore it"]);
    // A declared rule accepts other stdout; the recorded one stays in the baseline.
    h.python("Python 3.13.0", true);
    assert_eq!(h.add(&[2]).unwrap().added, 1);
    let recorded = h.kernel().baseline(unit()).unwrap().required_commands;
    assert_eq!(recorded["python"], "Python 3.12.1");
}

#[test]
fn a_unit_that_starts_without_inputs_has_nothing_eligible_for_hiding() {
    let h = Calc::discovered(&[]);
    let events = h.events().len();
    let response = h.record();
    assert_eq!(response.without_inputs, [UNIT]);
    assert!(response.recorded.is_empty() && response.pending.is_empty());
    assert_eq!(h.events().len(), events);
    assert_eq!(h.status().status, UnitStatus::Discovered);

    assert_eq!(h.add(&[1, 2]).unwrap().added, 2);
    assert_eq!(last_entry(&h).extends, Some(None));
    assert_eq!(last_entry(&h).added, Some([1, 2].map(id).to_vec()));
    h.add(&[3]).unwrap();
    assert!(h.gate().passed);
    h.policy(1, json!({"hidden_count": 1}));
    let gate = h.gate();
    assert_eq!(
        gate.reasons,
        ["gate policy requires 1 hidden scenarios, but only 0 are eligible"]
    );
}

#[test]
fn a_unit_without_inputs_does_not_stop_the_others() {
    let h = Calc::discovered(&[1]);
    h.units.borrow_mut().push("empty".into());
    h.kernel().discover().unwrap();
    let response = h.record();
    assert_eq!(response.recorded[0].unit, UNIT);
    assert_eq!(response.recorded[0].added, None);
    assert_eq!(response.without_inputs, ["empty"]);
}

#[test]
fn the_requester_cannot_choose_the_inputs_of_a_first_baseline() {
    let h = Calc::discovered(&[1, 2]);
    refused(h.add(&[3]), &[UNIT, "run `ata start` first"]);
    assert_eq!(h.status().status, UnitStatus::Discovered);
    h.record();
    assert_eq!(h.add(&[3]).unwrap().added, 1);
}

#[test]
fn an_unstable_input_is_refused_by_name_and_nothing_is_published() {
    // A first recording, a pool addition and a requested addition refuse it alike.
    let h = Calc::discovered(&[1, 2]);
    h.unstable.borrow_mut().insert(id(2));
    let agent_record = |h: &Calc| {
        h.agent_kernel()
            .record(RecordRequest { units: None })
            .map_err(ata_kernel::sanitize_recording_error)
    };
    refused(agent_record(&h), &[UNIT, &id(2)]);
    assert_eq!(h.status().status, UnitStatus::Discovered);

    h.pool.borrow_mut().pop();
    h.record();
    let events = h.events().len();
    refused(h.add(&[3, 2]), &[UNIT, &id(2)]);
    h.pool.borrow_mut().push(scenario(2));
    refused(agent_record(&h), &[UNIT, &id(2)]);
    assert_eq!(h.events().len(), events);
    assert_eq!(h.baseline(), [id(1)]);

    // An unstable recorded input is reported as such and never staged as a change.
    h.pool.borrow_mut().pop();
    h.unstable.borrow_mut().insert(id(1));
    refused(
        agent_record(&h),
        &["different results", "1 recorded inputs"],
    );
    refused(
        h.kernel().record(RecordRequest { units: None }),
        &["different results", &id(1)],
    );
    assert_eq!(h.events().len(), events);
}

#[test]
fn an_undecided_exclusion_lets_a_recording_pass_but_no_gate() {
    let h = Calc::discovered(&[1]);
    h.unstable.borrow_mut().extend([1, 2, 3].map(id));
    let rule = |category: &str| {
        let selector = json!({"path": "after-call:$.result.ok"});
        json!({"log": {"category": category, "selector": selector}})
    };
    // A permission says nothing about the original.
    let permission = h.propose_contract(rule("may-differ"), &[]).unwrap();
    let record = || h.kernel().record(RecordRequest { units: None });
    refused(record(), &["different results", &id(1)]);
    h.decide(&permission, false).unwrap();

    let exclusion = h.propose_contract(rule("excluded"), &[]).unwrap();
    assert_eq!(h.record().recorded[0].unit, UNIT);
    assert_eq!(h.add(&[2]).unwrap().added, 1);
    // What only the proposal covers is not put to the user as a change.
    assert_eq!(h.record().unchanged, [UNIT]);
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons.join("\n").contains("does not reproduce"),
        "{:?}",
        gate.reasons
    );
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let pending = h.record().pending.remove(0);
    assert!(
        pending.reason.starts_with("the original changed since"),
        "{}",
        pending.reason
    );
    *h.orig_rev.borrow_mut() = "orig-1".into();

    h.decide(&exclusion, false).unwrap();
    refused(h.add(&[3]), &["different results", &id(3)]);
}

#[test]
fn an_undecided_type_check_lets_a_recording_pass_but_no_gate() {
    let h = Calc::discovered(&[1]);
    h.unstable.borrow_mut().insert(id(1));
    let rules = json!({"log": {
        "category": "match-type",
        "selector": {"path": "after-call:$.result.ok"}
    }});
    let proposal = h.propose_contract(rules, &[]).unwrap();
    assert_eq!(h.record().recorded[0].unit, UNIT);
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons.join("\n").contains("does not reproduce"),
        "{:?}",
        gate.reasons
    );
    h.decide(&proposal, true).unwrap();
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
}

#[test]
fn a_recording_drops_a_type_check_only_where_an_exclusion_covers_all_of_it() {
    let h = Calc::new(&[1]);
    let field = "after-call:$.result.ok{\"a\"}";
    let rule = |category: &str, selector: Json| {
        let rules = json!({"one": {"category": category, "selector": selector}});
        h.propose_contract(rules, &[]).unwrap()
    };
    let categories = || {
        let contract = h.kernel().contract_for_recording(UNIT, Vec::new()).unwrap();
        let mut rules = contract.rules.iter().map(|rule| rule.category.as_str());
        let mut found: Vec<_> = rules.by_ref().collect();
        found.sort_unstable();
        found
    };
    rule("match-type", json!({"path": field}));
    // An exclusion for one input leaves the check of the others.
    let whole = "after-call:$.result.ok";
    rule("excluded", json!({"path": whole, "scenario": id(1)}));
    assert_eq!(categories(), ["excluded", "match-type"]);
    rule("excluded", json!({"path": whole}));
    assert_eq!(categories(), ["excluded", "excluded"]);
}

#[test]
fn only_inputs_that_are_not_known_are_left_to_record() {
    let h = Calc::new(&[1]);
    h.returns(10, 100);
    h.queue(vec![sealed(10)]);
    assert!(h.gate().passed);
    let ids = |inputs: Vec<ata_types::scenario::Scenario>| -> Vec<String> {
        inputs.into_iter().map(|input| input.scenario_id).collect()
    };
    assert_eq!(ids(h.kernel().known_inputs(UNIT).unwrap()), [1, 10].map(id));
    let given = Some([1, 2, 10].map(scenario).to_vec());
    let new = h.kernel().inputs_to_record(UNIT, given).unwrap();
    assert_eq!(ids(new), [id(2)]);

    // A new requirement in the pool has no result to record.
    h.pool.borrow_mut().extend([3, 4, 10].map(scenario));
    let required = json!({"new": {
        "category": "new-requirement",
        "selector": {"scenario": id(3), "path": "after-call:$"},
        "expected": {"result": {"ok": 30}},
    }});
    h.propose_contract(required, &[3]).unwrap();
    let new = h.kernel().inputs_to_record(UNIT, None).unwrap();
    assert_eq!(ids(new), [id(4)]);
}

#[test]
fn propose_contract_works_before_first_baseline_for_scenario_wide_rules() {
    let h = Calc::discovered(&[1]);
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": true},
        "rules": {
            "ignore-stderr": {
                "category": "excluded",
                "selector": {"path": "end:$.stderr"},
            },
            "ignore-file-changing.log": {
                "category": "excluded",
                "selector": {"path": "end:$.changed_files{\"changing.log\"}"},
            },
        },
    });
    let proposal = h
        .kernel()
        .propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: contract.to_string(),
            reason: "exclude changing log and stderr".into(),
        })
        .unwrap()
        .proposal;
    assert_eq!(
        h.kernel().pending_contract_proposals(UNIT).unwrap().len(),
        1
    );
    assert!(h.kernel().active_contract(UNIT).unwrap().is_implicit());

    h.decide(&proposal.id, true).unwrap();
    assert!(
        h.kernel()
            .pending_contract_proposals(UNIT)
            .unwrap()
            .is_empty()
    );
    let active = h.kernel().active_contract(UNIT).unwrap();
    assert!(!active.is_implicit());
    assert_eq!(active.revision, 1);
    assert_eq!(active.rules.len(), 2);
}

#[test]
fn recording_ignores_stale_other_unit_and_non_exclusion_proposals() {
    let h = Calc::discovered(&[1]);
    h.units.borrow_mut().push("other".into());
    h.kernel().discover().unwrap();
    h.unstable.borrow_mut().insert(id(1));

    // Another unit's undecided exclusion does not apply to UNIT.
    let other_contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "other",
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": true},
        "rules": {
            "ex": {"category": "excluded", "selector": {"path": "after-call:$.result.ok"}},
        },
    });
    h.kernel()
        .propose_contract(ProposeContractRequest {
            unit: "other".into(),
            contract: other_contract.to_string(),
            reason: "other unit".into(),
        })
        .unwrap();
    refused(
        h.kernel().record(RecordRequest {
            units: Some(vec![UNIT.into()]),
        }),
        &["different results", &id(1)],
    );

    // Two rev-1 proposals for UNIT: one empty, one with an exclusion.
    // Approving the empty one makes the exclusion proposal stale, so it must not apply.
    let empty = h.propose_contract(json!({}), &[]).unwrap();
    let stale_exclusion = h
        .propose_contract(
            json!({
                "ex": {"category": "excluded", "selector": {"path": "after-call:$.result.ok"}},
            }),
            &[],
        )
        .unwrap();
    h.decide(&empty, true).unwrap();
    assert!(
        h.kernel()
            .pending_contract_proposals(UNIT)
            .unwrap()
            .is_empty()
    );
    refused(
        h.kernel().record(RecordRequest {
            units: Some(vec![UNIT.into()]),
        }),
        &["different results", &id(1)],
    );

    // Rejecting a rev-2 exclusion records it in rejected_contract_proposals and leaves recording refused.
    let rev2 = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 2,
        "compare": {"key_order": false, "messages": false, "error_native": false},
        "rules": {
            "ex": {"category": "excluded", "selector": {"path": "after-call:$.result.ok"}},
        },
    });
    let p_rev2 = h
        .kernel()
        .propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: rev2.to_string(),
            reason: "rev 2".into(),
        })
        .unwrap()
        .proposal
        .id;
    h.decide(&p_rev2, false).unwrap();
    assert_eq!(
        h.kernel().rejected_contract_proposals(UNIT).unwrap().len(),
        1
    );
    let _ = stale_exclusion;
    refused(
        h.kernel().record(RecordRequest {
            units: Some(vec![UNIT.into()]),
        }),
        &["different results", &id(1)],
    );
}

#[test]
fn an_unchanged_recording_publishes_nothing_and_keeps_the_gate_current() {
    let h = Calc::new(&[1, 2]);
    assert!(h.gate().passed);
    let events = h.events().len();
    // Pool order does not matter.
    h.pool.borrow_mut().reverse();
    let response = h.record();
    assert_eq!(response.unchanged, [UNIT]);
    assert!(response.recorded.is_empty() && response.pending.is_empty());
    assert_eq!(h.events().len(), events);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn a_changed_original_waits_for_the_user_without_stopping_the_work() {
    let h = Calc::new(&[1, 2]);
    assert!(h.gate().passed);
    let recorded = last_entry(&h).baseline_digest;
    *h.orig_rev.borrow_mut() = "orig-2".into();
    h.orig_out.borrow_mut().insert(id(2), 21);

    let mut agent = h.agent_kernel();
    let mut response = agent.record(RecordRequest { units: None }).unwrap();
    let pending = response.pending.remove(0);
    for needle in [
        "the original changed",
        "1 of 2 recorded inputs have another result",
        "restoring the original settles this without a decision",
    ] {
        assert!(pending.reason.contains(needle), "{}", pending.reason);
    }
    assert!(!pending.reason.contains("sha256:"), "{}", pending.reason);
    let review = h.review(&pending.proposal).review.join("\n");
    assert!(
        review.contains(&format!(
            "changed result {} at after-call: {{\"result\":{{\"ok\":20}}}} -> {{\"result\":{{\"ok\":21}}}}",
            id(2)
        )),
        "{review}"
    );

    // The recorded baseline stays in force and every command but the gate goes on.
    assert_eq!(last_entry(&h).baseline_digest, recorded);
    assert!(agent.compare(unit()).unwrap().comparison.no_mismatch());
    agent.discover().unwrap();
    agent.agent_status(StatusRequest { unit: None }).unwrap();
    assert!(!ata_kernel::agent_gate_response(&agent.gate(unit()).unwrap()).passed);
    // New inputs must not take their results from the changed original.
    h.original_runs.borrow_mut().clear();
    refused(h.add(&[3]), &[UNIT, "restore it"]);
    assert!(h.original_runs.borrow().is_empty());
    // Recording again reuses the proposal.
    assert_eq!(h.record().pending[0].proposal, pending.proposal);

    // Restoring the original settles it without a decision.
    *h.orig_rev.borrow_mut() = "orig-1".into();
    h.orig_out.borrow_mut().insert(id(2), 20);
    assert_eq!(h.record().unchanged, [UNIT]);
    h.add(&[3]).unwrap();
    assert!(h.gate().passed);
    // The addition made the undecided replacement stale.
    assert_eq!(
        h.decide(&pending.proposal, true).unwrap_err().code,
        ErrorCode::ProposalChanged
    );
}

#[test]
fn a_changed_revision_needs_approval_even_when_every_result_is_the_same() {
    let h = Calc::new(&[1]);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let pending = h.record().pending.remove(0);
    assert!(!pending.reason.contains("another result"));
    h.decide(&pending.proposal, true).unwrap();
    // The approval waits for `record`, and an addition must not discard it.
    refused(
        h.add(&[2]),
        &[&pending.proposal, "run `ata start --again` first"],
    );
    let published = h.record().recorded.remove(0);
    assert_eq!(published.baseline_digest, pending.candidate_digest);
    assert_eq!(published.added, None);
    h.add(&[2]).unwrap();
    assert!(h.gate().passed);
}

#[test]
fn an_approved_candidate_of_another_original_is_never_published() {
    let h = Calc::new(&[1]);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let second = h.record().pending.remove(0);
    h.decide(&second.proposal, true).unwrap();
    *h.orig_rev.borrow_mut() = "orig-3".into();
    let third = h.record();
    assert!(third.recorded.is_empty());
    assert_ne!(third.pending[0].proposal, second.proposal);
    // An older stale approval does not hide the one that fits.
    h.decide(&third.pending[0].proposal, true).unwrap();
    let published = h.record().recorded.remove(0);
    assert_eq!(published.baseline_digest, third.pending[0].candidate_digest);

    // With the original restored, a stale approval blocks nothing.
    *h.orig_rev.borrow_mut() = "orig-4".into();
    let fourth = h.record().pending.remove(0);
    h.decide(&fourth.proposal, true).unwrap();
    *h.orig_rev.borrow_mut() = "orig-3".into();
    assert_eq!(h.record().unchanged, [UNIT]);
    assert_eq!(h.add(&[2]).unwrap().added, 1);
}

#[test]
fn deleting_a_pool_input_changes_nothing() {
    let h = Calc::new(&[1, 2]);
    assert!(h.gate().passed);
    h.pool.borrow_mut().remove(1);
    assert_eq!(h.status().status, UnitStatus::Verified);
    assert_eq!(h.record().unchanged, [UNIT]);
    h.target_out.borrow_mut().insert(id(2), -1);
    h.bump_target();
    assert!(!h.gate().passed, "the deleted input still counts");
}

#[test]
fn an_unrecorded_pool_input_makes_the_baseline_stale_until_it_is_added() {
    let h = Calc::new(&[1]);
    assert!(h.gate().passed);
    h.returns(2, 20);
    h.pool.borrow_mut().insert(0, scenario(2));
    let stale = "stale baseline: the scenario pool has inputs that are not recorded; `ata start` records them";
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.reasons, [stale]);
    assert_eq!(h.gate().reasons, [stale]);
    refused(h.kernel().reproduce(UNIT.into(), None, None), &[stale]);
    let agent = ata_kernel::agent_gate_response(&h.agent_kernel().gate(unit()).unwrap());
    assert_eq!(agent.reasons, [stale]);

    let recorded = h.record().recorded.remove(0);
    assert_eq!(recorded.added, Some(1));
    assert_eq!(h.baseline(), [1, 2].map(id), "new inputs follow the old");
    assert!(h.gate().passed);
}

#[test]
fn an_added_sealed_scenario_is_never_drawn_or_counted() {
    let h = Calc::new(&[1]);
    for n in [10, 20, 30] {
        h.returns(n, n * 10);
    }
    h.policy(1, json!({"sealed": {"batch_size": 1}}));
    h.answer(MadeBatch {
        entries: vec![sealed(10), sealed(20)],
        ..MadeBatch::default()
    });
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();
    // The reply does not tell that the input was sealed.
    let reply = h.add(&[10]).unwrap();
    assert_eq!((reply.added, reply.known), (1, 0));

    h.policy(2, json!({"sealed": {"batch_size": 2}}));
    h.answer(MadeBatch {
        changing: 1,
        ..MadeBatch::default()
    });
    assert!(!h.gate().passed, "one unseen input is left of two");

    h.policy(3, json!({"sealed": {"batch_size": 1}}));
    h.maker.borrow_mut().answers.clear();
    h.queue(vec![sealed(30)]);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(
        h.report_json(&gate)["independence"]["sealed"]["batch_size"],
        2
    );
    // Neither an added nor a later removed input is made as unseen again.
    let removal = h.propose_removal(&[10]).unwrap();
    h.decide(&removal, true).unwrap();
    h.gate();
    let known = h.asked().pop().unwrap().known_ids;
    for n in [10, 20, 30] {
        assert!(known.contains(&id(n)), "{n}");
    }
}

#[test]
fn a_removal_counts_until_approval_then_stays_until_the_input_is_added_again() {
    let h = Calc::new(&[1, 2, 3]);
    h.returns(10, 100);
    h.stored(vec![sealed(10)]);
    h.target_out.borrow_mut().insert(id(3), -1);
    let proposal = h.propose_removal(&[3]).unwrap();
    // Undecided: the input counts, nobody waits, and a rejection changes nothing.
    assert!(!h.gate().passed);
    h.decide(&proposal, false).unwrap();
    assert_eq!(h.baseline().len(), 3);

    let proposal = h.propose_removal(&[3]).unwrap();
    let review = h.review(&proposal).review.join("\n");
    for needle in [
        "reason: covered elsewhere",
        &format!("removed input {}", id(3)),
        r#"{"result":{"ok":30}}"#,
    ] {
        assert!(review.contains(needle), "{review}");
    }
    h.original_runs.borrow_mut().clear();
    h.decide(&proposal, true).unwrap();
    assert!(h.original_runs.borrow().is_empty(), "nothing runs");
    assert_eq!(h.baseline(), [1, 2].map(id));
    assert_eq!(last_entry(&h).approval, Some(proposal));

    // The pool still holds it, yet recording passes over it and the gate ignores it.
    assert_eq!(h.record().unchanged, [UNIT]);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(
        gate.revealed_digest.is_some(),
        "sealed scenarios carry over"
    );

    assert_eq!(h.add(&[3]).unwrap().added, 1);
    assert_eq!(h.baseline(), [1, 2, 3].map(id));
    assert!(!h.gate().passed);
    // Whoever added it knows it, so it is no longer eligible for hiding.
    h.policy(1, json!({"hidden_count": 3}));
    assert_eq!(
        h.gate().reasons,
        ["gate policy requires 3 hidden scenarios, but only 2 are eligible"]
    );
}

#[test]
fn removals_are_refused_or_stale_when_they_do_not_fit() {
    let h = Calc::new(&[1, 2, 3]);
    h.returns(10, 100);
    h.returns(20, 200);
    h.policy(1, json!({"sealed": {"batch_size": 1}}));
    h.queue(vec![sealed(10)]);
    assert!(h.gate().passed);
    h.stored(vec![sealed(20)]);
    refused(h.propose_removal(&[]), &[UNIT]);
    refused(h.propose_removal(&[1, 2, 3]), &["at least one"]);
    refused(h.propose_removal(&[10]), &[&id(10), "contract rule"]);
    // An unspent sealed scenario looks like any unknown one.
    let reply = |n: i64| {
        let message = h.propose_removal(&[n]).unwrap_err().message;
        message.replace(&id(n), "INPUT")
    };
    assert_eq!(reply(20), reply(99));

    let first = h.propose_removal(&[1]).unwrap();
    let both = h.propose_removal(&[1, 2]).unwrap();
    let second = h.propose_removal(&[2]).unwrap();
    let last = h.propose_removal(&[3]).unwrap();
    // An addition leaves removals current; a removal only those it takes an input from.
    h.add(&[4]).unwrap();
    h.decide(&first, true).unwrap();
    assert_eq!(
        h.decide(&both, true).unwrap_err().code,
        ErrorCode::ProposalChanged
    );
    h.decide(&second, true).unwrap();
    assert_eq!(h.baseline(), [3, 4].map(id));
    // A replacement sets a new root.
    *h.orig_rev.borrow_mut() = "orig-2".into();
    replace(&h);
    assert_eq!(
        h.decide(&last, true).unwrap_err().code,
        ErrorCode::ProposalChanged
    );
}

#[test]
fn the_next_writing_command_completes_an_interrupted_removal() {
    type Command = fn(&Calc);
    let commands: [Command; 6] = [
        |h| drop(h.record()),
        |h| drop(h.add(&[3]).unwrap()),
        |h| drop(h.gate()),
        |h| drop(h.propose_removal(&[2]).unwrap()),
        |h| drop(h.propose_contract(json!({}), &[]).unwrap()),
        |h| drop(h.kernel().reproduce(UNIT.into(), None, None).unwrap()),
    ];
    for command in commands {
        let h = Calc::new(&[1, 2, 4]);
        let proposal = h.propose_removal(&[1]).unwrap();
        let approval = Event::Approve(Decision {
            proposal_digest: h.review(&proposal).proposal_digest,
            proposal: proposal.clone(),
            at: AT.into(),
            mode: None,
        });
        h.forge(approval, Vec::new());
        assert!(h.baseline().contains(&id(1)), "not published yet");
        let events = h.events().len();
        command(&h);
        let Event::Record(completed) = &h.events()[events] else {
            panic!("the removal is not completed first");
        };
        assert_eq!(completed.baselines[0].approval, Some(proposal));
        assert!(!h.baseline().contains(&id(1)));
    }
}

fn forge_entry(h: &Calc, set: &BaselineSet, entry: RecordEntry) {
    let text = set.to_canonical();
    let object = StagedObject::text(digest(&text), text);
    let entry = RecordEntry {
        unit: UNIT.into(),
        source: Some("py".into()),
        baseline_digest: object.digest.clone(),
        ..entry
    };
    let event = Event::Record(RecordEvent {
        at: AT.into(),
        baselines: vec![entry],
    });
    h.forge(event, vec![object]);
}

fn extends(extends: Option<String>, added: &[i64]) -> RecordEntry {
    RecordEntry {
        unit: String::new(),
        source: None,
        baseline_digest: String::new(),
        approval: None,
        extends: Some(extends),
        added: Some(added.iter().map(|&n| id(n)).collect()),
    }
}

/// The set of a unit that recorded `inputs`.
fn set_of(inputs: &[i64]) -> BaselineSet {
    Calc::new(inputs).kernel().baseline(unit()).unwrap()
}

/// Neither readers nor `record` accept the state; there is no lost object to replace.
fn invalid_state(h: &Calc) {
    let errors = [
        h.kernel().baseline(unit()).unwrap_err(),
        h.kernel().compare(unit()).unwrap_err(),
        h.kernel()
            .record(RecordRequest { units: None })
            .unwrap_err(),
        h.kernel().reproduce(UNIT.into(), None, None).unwrap_err(),
    ];
    for err in errors {
        assert_eq!(err.code, ErrorCode::InvalidStateFile, "{err}");
    }
}

#[test]
fn an_addition_whose_entry_disagrees_with_the_sets_is_invalid_state() {
    let cases: [(&[i64], &[i64], bool); 7] = [
        (&[1, 2, 3], &[3], true),
        // The entry names another input, one too many, or one too few.
        (&[1, 2, 3], &[4], false),
        (&[1, 2, 3], &[3, 4], false),
        (&[1, 2, 3, 4], &[3], false),
        // The set drops or moves an input, or the entry adds a recorded one.
        (&[2, 3], &[3], false),
        (&[3, 1, 2], &[3], false),
        (&[1, 2], &[2], false),
    ];
    for (set, added, valid) in cases {
        let h = Calc::new(&[1, 2]);
        let active = last_entry(&h).baseline_digest;
        forge_entry(&h, &set_of(set), extends(Some(active), added));
        if valid {
            assert_eq!(h.baseline(), [1, 2, 3].map(id));
        } else {
            invalid_state(&h);
            assert!(!h.gate().passed);
            assert_eq!(h.status().status, UnitStatus::Discovered);
        }
    }
    let h = Calc::discovered(&[]);
    forge_entry(&h, &set_of(&[1, 2]), extends(None, &[1]));
    invalid_state(&h);
}

#[test]
fn an_extension_must_name_the_active_baseline() {
    let replaced = RecordEntry {
        extends: None,
        added: None,
        ..extends(None, &[])
    };
    for entry in [
        extends(Some(digest("another set")), &[2]),
        extends(None, &[2]),
        replaced,
    ] {
        let h = Calc::new(&[1]);
        forge_entry(&h, &set_of(&[1, 2]), entry);
        invalid_state(&h);
    }
}

#[test]
fn a_removal_that_does_not_leave_exactly_the_other_inputs_is_invalid_state() {
    for (set, valid) in [
        (&[2, 3][..], true),
        (&[1, 2, 3], false),
        (&[1, 3], false),
        (&[3, 2], false),
        (&[2, 3, 4], false),
    ] {
        let h = Calc::new(&[1, 2, 3]);
        let proposal = h.propose_removal(&[1]).unwrap();
        let approval = Event::Approve(Decision {
            proposal_digest: h.review(&proposal).proposal_digest,
            proposal: proposal.clone(),
            at: AT.into(),
            mode: None,
        });
        h.forge(approval, Vec::new());
        let entry = RecordEntry {
            approval: Some(proposal),
            extends: None,
            added: None,
            ..extends(None, &[])
        };
        forge_entry(&h, &set_of(set), entry);
        if valid {
            assert_eq!(h.baseline(), [2, 3].map(id));
        } else {
            invalid_state(&h);
        }
    }
}

#[test]
fn reading_a_baseline_costs_the_same_after_a_hundred_additions() {
    let h = Calc::new(&[1]);
    h.add(&[2]).unwrap();
    let reads = h.baseline_reads();
    for n in 3..=101 {
        h.add(&[n]).unwrap();
    }
    assert_eq!(h.baseline_reads(), reads);
    assert_eq!(h.baseline(), (1..=101).map(id).collect::<Vec<_>>());
}

#[test]
fn a_lost_set_between_the_root_and_the_active_one_changes_nothing() {
    let h = Calc::new(&[1, 2]);
    h.add(&[3]).unwrap();
    let middle = last_entry(&h).baseline_digest;
    h.add(&[4]).unwrap();
    let removal = h.propose_removal(&[1]).unwrap();
    h.decide(&removal, true).unwrap();
    assert!(h.gate().passed);
    h.lose(&middle);
    assert_eq!(h.status().status, UnitStatus::Verified);
    assert_eq!(h.baseline(), [2, 3, 4].map(id));
    assert_eq!(h.add(&[5, 1]).unwrap().added, 2);
    assert_eq!(h.baseline(), [2, 3, 4, 5, 1].map(id));
    assert!(h.gate().passed);
}

#[test]
fn objects_of_an_earlier_root_are_only_needed_to_choose_hidden_inputs() {
    let h = Calc::new(&[1, 2, 3]);
    let first = last_entry(&h).baseline_digest;
    h.returns(10, 100);
    h.queue(vec![sealed(10)]);
    let batch = h.gate().revealed_digest.unwrap();
    *h.orig_rev.borrow_mut() = "orig-2".into();
    replace(&h);
    h.lose(&first);
    h.policy(1, json!({"hidden_count": 1}));
    assert!(h.gate().passed, "the replaced set is not needed");

    // Without the batch nobody can tell which inputs a gate already showed.
    h.lose(&batch);
    assert_eq!(h.baseline().len(), 3);
    assert_eq!(
        h.gate_again().reasons,
        ["gate policy requires 1 hidden scenarios, but only 0 are eligible"]
    );
    h.policy(2, json!({}));
    assert!(h.gate().passed);
}

#[test]
fn a_lost_root_or_active_set_or_revealed_batch_can_still_be_replaced() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Lost {
        Root,
        Active,
        Both,
        Batch,
    }
    for lost in [Lost::Root, Lost::Active, Lost::Both, Lost::Batch] {
        let h = Calc::new(&[1, 2]);
        let root = last_entry(&h).baseline_digest;
        h.returns(10, 100);
        h.queue(vec![sealed(10)]);
        let batch = h.gate().revealed_digest.unwrap();
        h.add(&[3]).unwrap();
        let active = last_entry(&h).baseline_digest;
        if matches!(lost, Lost::Root | Lost::Both) {
            h.lose(&root);
        }
        if matches!(lost, Lost::Active | Lost::Both) {
            h.lose(&active);
        }
        if lost == Lost::Batch {
            h.lose(&batch);
        }
        assert_eq!(
            h.kernel().baseline(unit()).unwrap_err().code,
            ErrorCode::InvalidStateFile
        );
        assert!(!h.gate().passed);

        let pending = h.record().pending.remove(0);
        assert!(pending.reason.contains("cannot be read"), "{lost:?}");
        assert!(!pending.reason.contains("sha256:"), "{lost:?}");
        let review = h.review(&pending.proposal).review.join("\n");
        assert!(
            review.contains(&format!("former baseline {active}: unavailable")),
            "{review}"
        );
        // Whatever is still known to be lost is listed; input 3 was never in the pool.
        let keeps_added = matches!(lost, Lost::Root | Lost::Batch);
        assert_eq!(
            review.contains(&format!("lost: input {} would", id(3))),
            !keeps_added,
            "{review}"
        );
        assert_eq!(
            review.contains(&format!("lost: input {}, revealed", id(10))),
            lost != Lost::Batch,
            "{review}"
        );
        assert_eq!(
            review.contains("lost: the inputs of 1 batches"),
            lost == Lost::Batch,
            "{review}"
        );
        h.decide(&pending.proposal, true).unwrap();
        h.record();
        let inputs: &[i64] = if keeps_added { &[1, 2, 3] } else { &[1, 2] };
        assert_eq!(
            h.baseline(),
            inputs.iter().map(|&n| id(n)).collect::<Vec<_>>()
        );
        let gate = h.gate();
        assert!(gate.passed, "{lost:?}: {:?}", gate.reasons);
    }
}

#[test]
fn a_lost_baseline_keeps_removals_and_needs_pool_inputs() {
    let h = Calc::new(&[1, 2, 3]);
    let done = h.propose_removal(&[1]).unwrap();
    h.decide(&done, true).unwrap();
    // Approved, but interrupted before its publication.
    let interrupted = h.propose_removal(&[2]).unwrap();
    h.forge(
        Event::Approve(Decision {
            proposal_digest: h.review(&interrupted).proposal_digest,
            proposal: interrupted,
            at: AT.into(),
            mode: None,
        }),
        Vec::new(),
    );
    h.lose(&last_entry(&h).baseline_digest);
    let pool = h.pool.take();
    refused(
        h.kernel().record(RecordRequest { units: None }),
        &[UNIT, "Restore the lost files"],
    );
    *h.pool.borrow_mut() = pool;
    // A lost candidate does not block the unit either.
    let lost = h.record().pending.remove(0);
    h.decide(&lost.proposal, true).unwrap();
    h.lose(&lost.candidate_digest);
    replace(&h);
    assert_eq!(h.baseline(), [id(3)]);
    // The replacement overtook the interrupted removal, which still holds.
    assert_eq!(h.record().unchanged, [UNIT]);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
}

#[test]
fn a_deleted_baseline_does_not_hide_a_dropped_failing_input_from_the_user() {
    let unlisted = "lost: recorded inputs that cannot be listed";
    let failed = "the unit's last gate failed";
    let review = |h: &Calc| {
        let pending = h.record().pending.remove(0);
        h.review(&pending.proposal).review.join("\n")
    };
    let drop_failing = |h: &Calc| {
        h.target_out.borrow_mut().insert(id(2), 0);
        assert!(!h.gate().passed);
        h.pool.borrow_mut().retain(|s| s.scenario_id != id(2));
    };
    // The only set is gone, so nothing can name input 2.
    let h = Calc::new(&[1, 2]);
    drop_failing(&h);
    h.lose(&last_entry(&h).baseline_digest);
    let shown = review(&h);
    assert!(
        shown.contains(unlisted) && shown.contains(failed),
        "{shown}"
    );

    // The set at the root still names it.
    let h = Calc::new(&[1, 2]);
    h.add(&[3]).unwrap();
    drop_failing(&h);
    h.lose(&last_entry(&h).baseline_digest);
    let shown = review(&h);
    assert!(!shown.contains(unlisted), "{shown}");
    assert!(shown.contains(failed), "{shown}");
    assert!(
        shown.contains(&format!("lost: input {} would", id(2))),
        "{shown}"
    );
}

#[test]
fn the_original_gives_back_a_lost_set_without_a_decision() {
    let h = Calc::new(&[1, 2]);
    h.returns(10, 100);
    h.queue(vec![sealed(10)]);
    assert!(h.gate().revealed_digest.is_some());
    let events = h.events().len();
    h.lose(&last_entry(&h).baseline_digest);
    assert_eq!(h.record().unchanged, [UNIT]);
    assert_eq!(h.events().len(), events);
    // What the gate revealed is still there.
    assert!(h.agent_sees().contains(&id(10)));
    assert!(h.gate().passed);
}

#[test]
fn a_lost_undecided_candidate_is_staged_again() {
    let h = Calc::new(&[1, 2]);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let lost = h.record().pending.remove(0);
    h.lose(&lost.candidate_digest);
    let staged = h.record().pending.remove(0);
    assert_ne!(staged.proposal, lost.proposal);
    h.decide(&staged.proposal, true).unwrap();
    assert_eq!(h.record().recorded.len(), 1);
    assert!(h.gate().passed);
}

#[test]
fn a_review_names_lost_inputs_that_only_the_log_still_names() {
    let h = Calc::discovered(&[]);
    for n in [1, 2, 3] {
        h.returns(n, n * 10);
    }
    h.add(&[1, 2]).unwrap();
    h.add(&[3]).unwrap();
    let sets: Vec<String> = h
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Record(record) => Some(record.baselines[0].baseline_digest.clone()),
            _ => None,
        })
        .collect();
    sets.iter().for_each(|set| h.lose(set));
    h.pool.borrow_mut().push(scenario(1));
    let pending = h.record().pending.remove(0);
    let review = h.review(&pending.proposal).review.join("\n");
    assert!(!review.contains("cannot be listed"), "{review}");
    for n in [2, 3] {
        assert!(
            review.contains(&format!("lost: input {} would", id(n))),
            "{review}"
        );
    }
}

#[test]
fn an_approved_candidate_does_not_bring_back_an_input_whose_removal_was_approved() {
    let h = Calc::new(&[1, 2]);
    let recorded = last_entry(&h).baseline_digest;
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let staged = h.record().pending.remove(0);
    let removal = h.propose_removal(&[1]).unwrap();
    h.forge(
        Event::Approve(Decision {
            proposal_digest: h.review(&removal).proposal_digest,
            proposal: removal,
            at: AT.into(),
            mode: None,
        }),
        Vec::new(),
    );
    h.lose(&recorded);
    h.decide(&staged.proposal, true).unwrap();
    replace(&h);
    assert_eq!(h.baseline(), [id(2)]);
    assert_eq!(h.record().unchanged, [UNIT]);
}

#[test]
fn damage_does_not_hide_a_changed_original() {
    let changed = "the original changed since it was recorded";
    let h = Calc::new(&[1, 2]);
    let root = last_entry(&h).baseline_digest;
    h.add(&[3]).unwrap();
    h.lose(&last_entry(&h).baseline_digest);
    let reason = |h: &Calc| h.record().pending.remove(0).reason;
    let damaged = reason(&h);
    assert!(damaged.contains("cannot be read"), "{damaged}");
    assert!(!damaged.contains("restoring the original"), "{damaged}");

    *h.orig_rev.borrow_mut() = "orig-2".into();
    h.orig_out.borrow_mut().insert(id(1), 11);
    let both = reason(&h);
    for part in [
        "cannot be read",
        changed,
        "1 of 2 recorded inputs have another result",
        "restoring the original",
    ] {
        assert!(both.contains(part), "{both}");
    }
    let pending = h.record().pending.remove(0);
    let review = h.review(&pending.proposal).review.join("\n");
    assert!(
        review.contains("former original revision: orig-1"),
        "{review}"
    );

    // Without any set there is nothing to compare with.
    h.lose(&root);
    let unknown = reason(&h);
    assert!(unknown.contains("cannot be told"), "{unknown}");
}

#[test]
fn nothing_is_sealed_while_an_input_that_a_gate_showed_cannot_be_read() {
    let h = Calc::new(&[1]);
    h.returns(10, 100);
    h.queue(vec![sealed(10)]);
    let batch = h.gate().revealed_digest.unwrap();
    *h.orig_rev.borrow_mut() = "orig-2".into();
    replace(&h);
    h.lose(&batch);
    h.queue(vec![sealed(10)]);
    let asked = h.asked().len();
    let gate = h.gate();
    assert_eq!(h.asked().len(), asked);
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(gate.revealed_digest, None);
    assert_eq!(
        h.report_json(&gate)["independence"]["sealed"]["status"],
        "unavailable"
    );
}

#[test]
fn an_agent_reads_only_the_number_of_recorded_inputs_in_a_refusal() {
    let agent_record = |h: &Calc| {
        h.agent_kernel()
            .record(RecordRequest { units: None })
            .map_err(ata_kernel::sanitize_recording_error)
            .unwrap_err()
    };
    let recorded = |h: &Calc, message: &str| {
        for id in h.baseline() {
            assert!(!message.contains(&id), "{message}");
        }
    };
    type Fault = fn(&Calc) -> std::cell::RefMut<'_, BTreeSet<String>>;
    let faults: [Fault; 3] = [
        |h| h.unstable.borrow_mut(),
        |h| h.failing.borrow_mut(),
        |h| h.silent.borrow_mut(),
    ];
    for fault in faults {
        let h = Calc::new(&[1, 2, 3, 4]);
        h.policy(1, json!({"hidden_count": 2}));
        h.gate();
        h.pool.borrow_mut().push(scenario(5));
        fault(&h).extend([1, 2, 5].map(id));
        // Input 5 is new in this request; whether 1 and 2 are hidden stays unknown.
        let err = agent_record(&h);
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert!(err.message.contains(&id(5)), "{err}");
        assert!(err.message.contains("2 recorded inputs"), "{err}");
        assert!(!err.message.contains(RAW_DIAGNOSTIC), "{err}");
        recorded(&h, &err.message);
        // Without its set, a pool input can be a recorded one.
        h.lose(&last_entry(&h).baseline_digest);
        let err = agent_record(&h);
        assert!(!err.message.contains("sha256:"), "{err}");
    }

    // A component the target stopped supporting.
    let h = Calc::discovered(&[1]);
    h.observations.borrow_mut().push("stdout".into());
    h.pool.borrow_mut().push(printing_scenario(2));
    h.record();
    h.observations.borrow_mut().pop();
    h.pool.borrow_mut().push(printing_scenario(3));
    let err = agent_record(&h);
    assert_eq!(err.code, ErrorCode::UnsupportedObservation);
    assert!(err.message.contains("stdout"), "{err}");
    assert!(
        err.message.contains(&printing_scenario(3).scenario_id),
        "{err}"
    );
    assert!(err.message.contains("1 recorded inputs"), "{err}");
    recorded(&h, &err.message);
}

#[test]
fn an_input_revealed_under_an_earlier_root_is_never_sealed_as_unseen() {
    let h = Calc::new(&[1]);
    h.returns(10, 100);
    h.queue(vec![sealed(10)]);
    assert!(h.gate().revealed_digest.is_some());
    *h.orig_rev.borrow_mut() = "orig-2".into();
    replace(&h);
    h.queue(vec![sealed(10)]);
    let err = h.kernel().reproduce(UNIT.into(), None, None).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure, "{err}");
    assert!(h.asked().pop().unwrap().known_ids.contains(&id(10)));
}

#[test]
fn a_replacement_cannot_override_an_approved_requirement() {
    let h = Calc::new(&[1]);
    h.pool.borrow_mut().push(scenario(5));
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let staged = h.record().pending.remove(0);
    let rules = json!({"required": {
        "category": "new-requirement",
        "selector": {"scenario": id(5), "path": "after-call:$"},
        "expected": {"result": {"ok": 55}}
    }});
    let contract = h.propose_contract(rules, &[5]).unwrap();
    h.decide(&contract, true).unwrap();
    h.decide(&staged.proposal, true).unwrap();
    h.record();
    assert_eq!(h.baseline(), [1, 5].map(id));
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons[0].contains("already has a baseline"),
        "{:?}",
        gate.reasons
    );
    assert_eq!(h.report_json(&gate)["kernel_checks"]["bindings"], "fail");
}

#[test]
fn identical_bytes_published_again_get_a_new_root() {
    let h = Calc::new(&[1, 2, 3, 4]);
    let first = last_entry(&h).baseline_digest;
    for n in [10, 20] {
        h.returns(n, n * 10);
    }
    h.policy(1, json!({"hidden_count": 1, "sealed": {"batch_size": 1}}));
    h.queue(vec![sealed(10)]);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(h.agent_sees().contains(&id(10)));
    h.stored(vec![sealed(20)]);

    *h.orig_rev.borrow_mut() = "orig-2".into();
    let staged = h.record().pending.remove(0);
    let review = h.review(&staged.proposal).review;
    assert!(
        review
            .iter()
            .any(|line| line.starts_with("lost: ") && line.contains(&id(10))),
        "{review:?}"
    );
    replace(&h);
    *h.orig_rev.borrow_mut() = "orig-1".into();
    assert_eq!(replace(&h).baseline_digest, first);
    // The bytes the gate bound are active again, but the publication is another one.
    let changed = "baseline changed since gate".to_owned();
    assert!(h.status().reasons.contains(&changed));
    let latest = h.kernel().latest_gate(unit()).unwrap().unwrap();
    assert!(latest.stale_reasons.contains(&changed));

    // Neither revealed nor sealed scenarios nor the partition of the first root apply.
    assert!(
        h.agent_sees().is_empty(),
        "no partition drawn for this root"
    );
    let asked = h.asked().len();
    h.target_runs.borrow_mut().clear();
    let gate = h.gate();
    assert!(!gate.passed, "nothing can be varied");
    assert_eq!(h.asked().len(), asked + 1);
    assert!(!h.target_runs.borrow().concat().contains(&id(20)));
    assert!(!h.agent_sees().contains(&id(10)));
}

#[test]
fn a_new_root_does_not_make_known_inputs_eligible_for_hiding() {
    let h = Calc::new(&[1, 2]);
    h.add(&[3]).unwrap();
    *h.orig_rev.borrow_mut() = "orig-2".into();
    replace(&h);
    assert_eq!(h.baseline(), [1, 2, 3].map(id));
    h.policy(1, json!({"hidden_count": 3}));
    assert_eq!(
        h.gate().reasons,
        ["gate policy requires 3 hidden scenarios, but only 2 are eligible"]
    );
    h.policy(2, json!({"hidden_count": 2}));
    assert!(h.gate().passed);
    assert_eq!(h.agent_sees(), BTreeSet::from([id(3)]));
}

#[test]
fn an_input_with_an_undecided_new_requirement_is_not_recorded_and_stops_only_itself() {
    let h = Calc::new(&[1]);
    let rules = json!({"required": {
        "category": "new-requirement",
        "selector": {"scenario": id(5), "path": "after-call:$"},
        "expected": {"result": {"ok": 55}}
    }});
    let contract = h.propose_contract(rules, &[5]).unwrap();
    // The undecided contract stops no other work.
    let mut agent = h.agent_kernel();
    agent.compare(unit()).unwrap();
    assert_eq!(h.add(&[2]).unwrap().added, 1);
    h.propose_removal(&[2]).unwrap();
    refused(h.add(&[3, 5]), &[&id(5), &contract]);
    h.pool.borrow_mut().push(scenario(5));
    assert_eq!(h.record().unchanged, [UNIT], "record passes over it");
    assert_eq!(h.baseline(), [1, 2].map(id));
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(
        gate.reasons[0].contains("new requirement") && gate.reasons[0].contains(&contract),
        "{:?}",
        gate.reasons
    );

    h.decide(&contract, true).unwrap();
    refused(h.add(&[5]), &[&id(5), "active contract"]);
    assert_eq!(h.record().unchanged, [UNIT], "record passes over it");
    h.target_out.borrow_mut().insert(id(5), 55);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(gate.counts["meets-requirement"], 1);
}

#[test]
fn contract_rules_can_name_a_revealed_input_and_outlive_a_removed_one() {
    let h = Calc::new(&[1, 2]);
    h.returns(10, 100);
    h.target_out.borrow_mut().insert(id(10), 101);
    let rule = |n: i64| {
        json!({
            "category": "may-differ",
            "selector": {"scenario": id(n), "path": "after-call:$.result.ok"}
        })
    };
    h.stored(vec![sealed(10)]);
    refused(
        h.propose_contract(json!({"sealed": rule(10)}), &[]),
        &["not in scope"],
    );
    assert!(!h.gate().passed, "the sealed scenario differs");
    let contract = h
        .propose_contract(json!({"revealed": rule(10), "recorded": rule(2)}), &[])
        .unwrap();
    h.decide(&contract, true).unwrap();
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(gate.counts["differs-as-allowed"], 1);

    let removal = h.propose_removal(&[2]).unwrap();
    let review = h.review(&removal).review.join("\n");
    assert!(
        review.contains("rule \"recorded\" names this input and would no longer apply"),
        "{review}"
    );
    h.decide(&removal, true).unwrap();
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(
        h.report_json(&gate)["arms"][0]["unapplied"],
        json!(["recorded"])
    );
}

#[test]
fn recovery_needs_an_approved_first_baseline_before_inputs_can_be_added() {
    let h = Calc::new(&[1]);
    h.add(&[2]).unwrap();
    h.gate();
    h.store.0.borrow_mut().log.pop();
    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    refused(h.add(&[3]), &["recovery", "run `ata start` first"]);

    let pending = h.record().pending.remove(0);
    assert!(
        pending.reason.contains("after recovery"),
        "{}",
        pending.reason
    );
    assert!(!pending.reason.contains("restor"), "{}", pending.reason);
    let review = h.review(&pending.proposal).review.join("\n");
    assert!(review.contains("not trusted"), "{review}");
    assert!(
        review.contains(&format!("lost: input {}", id(2))),
        "{review}"
    );
    h.decide(&pending.proposal, true).unwrap();
    h.record();
    assert_eq!(h.baseline(), [id(1)]);
    assert_eq!(h.add(&[2]).unwrap().added, 1);
}

#[test]
fn a_recovered_unit_with_an_empty_pool_is_told_to_give_inputs() {
    let h = Calc::discovered(&[]);
    h.add(&[1]).unwrap();
    h.gate();
    h.store.0.borrow_mut().log.pop();
    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    assert_eq!(h.record().without_inputs, [UNIT]);
    let error = h.add(&[1]).unwrap_err();
    assert!(
        error.message.contains("`ata start --inputs FILE`"),
        "{error:?}"
    );
    // The pinned copy of the pool stays empty, so a filled file records nothing.
    assert!(!error.message.contains("pool file"), "{error:?}");
    h.pool.borrow_mut().push(scenario(1));
    replace(&h);
    assert_eq!(h.add(&[2]).unwrap().added, 1);
}

/// A unit without a pool whose history lost its trust.
fn untrusted(inputs: &[i64]) -> Calc {
    let h = Calc::discovered(&[]);
    for &n in inputs {
        h.returns(n, n * 10);
    }
    h.add(inputs).unwrap();
    h.gate();
    h.store.0.borrow_mut().log.pop();
    h
}

/// The same after the user recovered it.
fn recovered(inputs: &[i64]) -> Calc {
    let h = untrusted(inputs);
    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    h
}

/// Record given inputs as an agent.
fn give(h: &Calc, inputs: &[i64]) -> Result<RecordResponse, ApiError> {
    h.agent_kernel().record_inputs(AddInputsRequest {
        units: vec![UnitInputs {
            unit: UNIT.into(),
            scenarios: inputs.iter().map(|&n| scenario(n)).collect(),
        }],
    })
}

#[test]
fn given_inputs_after_a_recovery_have_no_effect_until_the_user_approves_them() {
    let h = recovered(&[1, 2, 3]);
    let response = give(&h, &[1, 2, 2]).unwrap();
    assert!(response.recorded.is_empty() && response.unchanged.is_empty());
    let [pending] = &response.pending[..] else {
        panic!("{response:?}");
    };
    for needle in [
        "after recovery",
        "from 2 given inputs",
        "1 known input would no longer be compared",
    ] {
        assert!(pending.reason.contains(needle), "{}", pending.reason);
    }
    let review = h.review(&pending.proposal).review.join("\n");
    assert!(
        review.contains(&format!("lost: input {}", id(3))),
        "{review}"
    );
    assert_eq!(h.status().status, UnitStatus::Discovered);
    let shown = h.agent_kernel().agent_inputs(unit()).unwrap();
    assert!(shown.scenarios.is_empty() && !shown.undrawn);
    assert!(!h.gate().passed);
    // The same inputs open no second proposal, and an addition does not go around it.
    assert_eq!(
        give(&h, &[1, 2]).unwrap().pending[0].proposal,
        pending.proposal
    );
    refused(h.add(&[1]), &["needs the user's approval"]);

    // Approved, the same request publishes it and adds what is new since then.
    h.decide(&pending.proposal, true).unwrap();
    let published = give(&h, &[1, 2, 3]).unwrap();
    assert!(published.pending.is_empty() && published.unchanged.is_empty());
    let recorded: Vec<_> = published
        .recorded
        .iter()
        .map(|entry| (entry.proposal.as_deref(), entry.added))
        .collect();
    assert_eq!(
        recorded,
        [(Some(pending.proposal.as_str()), None), (None, Some(1))]
    );
    assert_eq!(h.baseline(), [1, 2, 3].map(id));
    assert!(h.gate().passed);
    assert_eq!(give(&h, &[2]).unwrap().unchanged, [UNIT]);
}

/// No input is hidden, whatever the policy asks for.
fn hides_nothing(h: &Calc) {
    h.policy(1, json!({"hidden_count": 1}));
    assert_eq!(
        h.gate().reasons,
        ["gate policy requires 1 hidden scenarios, but only 0 are eligible"]
    );
    h.policy(2, json!({"hidden_count": 0}));
    assert!(h.gate().passed);
    assert_eq!(h.agent_sees(), h.baseline().into_iter().collect());
}

#[test]
fn inputs_given_after_a_recovery_are_never_hidden() {
    use ata_types::decisions::DecisionMode;
    // Published by the next request, by a recording, and at once under a mode.
    for way in 0..3 {
        let h = recovered(&[1, 2]);
        if way == 2 {
            let mode = DecisionMode::Skip;
            h.kernel().set_mode(SetModeRequest { mode }).unwrap();
        }
        let proposal = match give(&h, &[2, 1]).unwrap().pending.pop() {
            Some(pending) => {
                h.decide(&pending.proposal, true).unwrap();
                match way {
                    0 => drop(give(&h, &[1, 2]).unwrap()),
                    _ => drop(h.record()),
                }
                pending.proposal
            }
            None => "p-1".into(),
        };
        let entry = last_entry(&h);
        assert!(entry.approval.is_some(), "{proposal}");
        assert_eq!(entry.extends, Some(None));
        assert_eq!(entry.added, Some([2, 1].map(id).to_vec()));
        if way == 2 {
            // The user would have to end the mode first to set the policies here.
            let mode = DecisionMode::Ask;
            h.kernel().set_mode(SetModeRequest { mode }).unwrap();
        }
        hides_nothing(&h);
        // A later replacement has a new root and still knows them.
        *h.orig_rev.borrow_mut() = "orig-2".into();
        replace(&h);
        h.policy(3, json!({"hidden_count": 1}));
        assert!(!h.gate().passed);
    }
}

#[test]
fn a_recovered_pool_can_be_hidden_only_when_nothing_of_it_was_left_out() {
    let recovered = |required: &[i64]| {
        let h = Calc::new(&[1, 2]);
        h.gate();
        h.store.0.borrow_mut().log.pop();
        h.kernel().recover(reviewed(&h.store)).unwrap();
        h.kernel().discover().unwrap();
        if let [n] = required {
            let rules = json!({"required": {
                "category": "new-requirement",
                "selector": {"scenario": id(*n), "path": "after-call:$"},
                "expected": {"result": {"ok": n * 10}}
            }});
            h.propose_contract(rules, required).unwrap();
        }
        replace(&h);
        h
    };
    let h = recovered(&[]);
    assert_eq!(last_entry(&h).extends, None);
    h.policy(1, json!({"hidden_count": 1}));
    assert!(h.gate().passed);

    // Whoever proposed the contract chose which inputs are left.
    let h = recovered(&[2]);
    let entry = last_entry(&h);
    assert_eq!(entry.extends, Some(None));
    assert_eq!(entry.added, Some(vec![id(1)]));
}

#[test]
fn a_log_from_before_given_inputs_were_named_stays_readable() {
    let h = recovered(&[1, 2]);
    let pending = give(&h, &[1, 2]).unwrap().pending.remove(0);
    h.decide(&pending.proposal, true).unwrap();
    let mut entry = RecordEntry {
        unit: UNIT.into(),
        source: Some("py".into()),
        baseline_digest: pending.candidate_digest,
        approval: Some(pending.proposal),
        extends: None,
        added: None,
    };
    let record = |h: &Calc, entry: &RecordEntry| {
        let event = RecordEvent {
            at: AT.into(),
            baselines: vec![entry.clone()],
        };
        h.forge(Event::Record(event), Vec::new());
    };
    record(&h, &entry);
    assert_eq!(h.baseline(), [1, 2].map(id));
    assert_eq!(h.status().status, UnitStatus::Recorded);
    assert!(h.gate().passed);
    assert_eq!(h.add(&[3]).unwrap().added, 1);
    // The log does not say that they were given.
    h.policy(1, json!({"hidden_count": 2}));
    assert!(h.gate().passed);

    // The new form is only for the first baseline.
    let changed = {
        *h.orig_rev.borrow_mut() = "orig-2".into();
        h.record().pending.remove(0)
    };
    h.decide(&changed.proposal, true).unwrap();
    entry.baseline_digest = changed.candidate_digest;
    entry.approval = Some(changed.proposal);
    entry.extends = Some(None);
    entry.added = Some([1, 2, 3].map(id).to_vec());
    record(&h, &entry);
    let error = h.kernel().baseline(unit()).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidStateFile);
}

#[test]
fn a_rejected_first_recording_is_not_published_and_no_mode_accepts_the_next() {
    let h = recovered(&[1]);
    let first = give(&h, &[1]).unwrap().pending.remove(0);
    h.decide(&first.proposal, false).unwrap();
    assert!(h.record().recorded.is_empty());
    let mode = ata_types::decisions::DecisionMode::Skip;
    h.kernel().set_mode(SetModeRequest { mode }).unwrap();
    let second = give(&h, &[1]).unwrap().pending.remove(0);
    assert_ne!(second.proposal, first.proposal);
    assert_eq!(second.rejected_before, Some(first.proposal));
    assert_eq!(h.status().status, UnitStatus::Discovered);
}

#[test]
fn only_a_mode_set_after_the_recovery_takes_the_first_recording_at_once() {
    use ata_types::decisions::DecisionMode;
    let set = |h: &Calc, mode| drop(h.kernel().set_mode(SetModeRequest { mode }).unwrap());
    // The mode from before the recovery is no longer in force.
    let h = Calc::discovered(&[]);
    h.returns(1, 10);
    set(&h, DecisionMode::Skip);
    h.add(&[1]).unwrap();
    h.gate();
    h.store.0.borrow_mut().log.pop();
    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    assert_eq!(give(&h, &[1]).unwrap().pending.len(), 1);
    // `auto` does not cover a recording.
    set(&h, DecisionMode::Auto);
    assert_eq!(give(&h, &[1]).unwrap().pending.len(), 1);

    let h = recovered(&[1]);
    set(&h, DecisionMode::Skip);
    let response = give(&h, &[1]).unwrap();
    assert!(response.recorded[0].proposal.is_some());
    assert_eq!(h.baseline(), [id(1)]);
}

#[test]
fn an_unstable_given_input_after_a_recovery_stages_nothing() {
    let h = recovered(&[1, 2]);
    h.unstable.borrow_mut().insert(id(2));
    let events = h.events().len();
    refused(give(&h, &[1, 2]), &["different results", &id(2)]);
    refused(give(&h, &[]), &["names no input"]);
    // A pool of its own is recorded first, so that nobody chooses around it.
    h.pool.borrow_mut().push(scenario(1));
    refused(give(&h, &[1]), &["run `ata start` first"]);
    assert_eq!(h.events().len(), events);
}

#[test]
fn a_unit_asks_for_a_recovery_only_until_there_was_one() {
    let agent = |h: &Calc| {
        let mut kernel = h.agent_kernel();
        let state = kernel.agent_status(StatusRequest { unit: None });
        state.unwrap().remove(0)
    };
    let h = untrusted(&[1]);
    let old = "historical baseline is unauthenticated";
    assert!(h.status().reasons.contains(&old.to_owned()));
    let recovery = "migration history is unauthenticated; recovery is required";
    assert!(agent(&h).reasons.contains(&recovery.to_owned()));
    let inputs = h.agent_kernel().agent_inputs(unit()).unwrap_err();
    assert_eq!(inputs.code, ErrorCode::UnauthenticatedHistory);

    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    assert_eq!(h.status().reasons, ["no trusted baseline"]);
    assert_eq!(agent(&h).reasons, ["no trusted baseline"]);
    let at_rest = h.kernel().units_at_rest(StatusRequest { unit: None });
    let at_rest = at_rest.unwrap().remove(0);
    assert!(!at_rest.recorded && at_rest.problems.is_empty());
    let gate = h.gate();
    assert!(!gate.passed);
    assert_eq!(gate.reasons, ["no trusted baseline for this unit"]);
}

#[test]
fn recording_keeps_the_provenance_that_a_pool_input_states() {
    let mut input = scenario(1);
    input.provenance = sealed(1).scenario.provenance;
    assert!(input.provenance.is_some());
    let h = Calc::discovered(&[1]);
    *h.pool.borrow_mut() = vec![input.clone()];
    h.record();
    let recorded = h.kernel().baseline(unit()).unwrap();
    assert_eq!(recorded.scenarios[0].provenance, input.provenance);
}
