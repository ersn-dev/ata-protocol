//! Kernel tests for sealed batches made in the final check (verification §4.2, §6.1 and §6.5).

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use ata_types::api::*;
use ata_types::json::serde_json::{Value as Json, json};
use ata_types::policy::{ToolPolicyDefaults, ToolSealedDefaults};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::{MadeBatch, MadeFrom, MakeBatch};
use ata_types::state::GateEvent;

use super::sealed::schema_validators;
use crate::support::{Calc, UNIT, id, sealed_entry, unit};

/// A sealed input for `n` on which both sides agree.
fn entry(h: &Calc, n: i64) -> SealedEntry {
    h.returns(n, n * 10);
    sealed_entry(n, n * 10, BaselineKind::Reproduced)
}

fn entries(h: &Calc, inputs: &[i64]) -> Vec<SealedEntry> {
    inputs.iter().map(|&n| entry(h, n)).collect()
}

/// A batch that stopped at a limit after dropping 17 failing and 13 changing inputs.
fn cut_off(entries: Vec<SealedEntry>) -> MadeBatch {
    MadeBatch {
        entries,
        failed: 17,
        changing: 13,
        exhausted: false,
    }
}

fn ids(inputs: &[i64]) -> BTreeSet<String> {
    inputs.iter().map(|&n| id(n)).collect()
}

fn varied(request: &MakeBatch) -> BTreeSet<String> {
    let inputs = request.inputs.iter();
    inputs.map(|s| s.scenario_id.clone()).collect()
}

fn gate_in(h: &Calc, mode: VerificationMode) -> GateEvent {
    let options = GateOptions {
        mode,
        ..GateOptions::default()
    };
    let mut kernel = h.kernel();
    kernel
        .gate_with_options(UNIT.into(), options)
        .unwrap()
        .event
}

fn separate_gate(h: &Calc, mode: VerificationMode) -> GateEvent {
    let options = GateOptions {
        env: GateEnvironment::Separate,
        mode,
        again: false,
        isolation: ExecutionIsolation {
            method: IsolationMethod::Separate,
            original_absent_checked: true,
        },
        original_present_paths: Vec::new(),
        copy_scan: None,
    };
    let mut kernel = h.kernel();
    kernel
        .gate_with_options(UNIT.into(), options)
        .unwrap()
        .event
}

/// `independence.sealed` of the gate's report, which must match the schema.
fn sealed(h: &Calc, gate: &GateEvent) -> Json {
    let report = h.report_json(gate);
    schema_validators().0.validate(&report).unwrap();
    report["independence"]["sealed"].clone()
}

/// The inputs that the gate ran in its sealed arm.
fn ran_sealed(h: &Calc, gate: &GateEvent) -> BTreeSet<String> {
    let report = h.report_json(gate);
    let arms = report["arms"].as_array().unwrap().iter();
    arms.filter(|arm| arm["kind"] == "sealed")
        .flat_map(|arm| arm["points"].as_array().unwrap())
        .map(|point| point["scenario_id"].as_str().unwrap().to_owned())
        .collect()
}

/// Whether the target ever ran input `n`.
fn target_ran(h: &Calc, n: i64) -> bool {
    h.target_runs.borrow().concat().contains(&id(n))
}

/// The origin of every batch in the report, in a fixed order.
fn origins(sealed: &Json) -> Vec<String> {
    let batches = sealed["batches"].as_array().unwrap().iter();
    let mut origins: Vec<String> = batches
        .map(|batch| batch["made_from"].as_str().unwrap().to_owned())
        .collect();
    origins.sort();
    origins
}

#[test]
fn a_failing_first_phase_makes_nothing() {
    let h = Calc::new(&[1]);
    h.target_out.borrow_mut().insert(id(1), -1);
    let gate = h.gate();
    assert!(!gate.passed);
    assert!(h.asked().is_empty());
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "not-run");
    assert_eq!(report["batch_size"], 0);
    assert!(report.get("batches").is_none(), "{report}");
}

#[test]
fn a_passing_first_phase_asks_once_and_runs_every_input() {
    let h = Calc::new(&[1, 2, 3]);
    let removal = h.propose_removal(&[3]).unwrap();
    h.decide(&removal, true).unwrap();
    let made = entries(&h, &[10, 11, 12]);
    h.answer(MadeBatch {
        entries: made,
        failed: 2,
        changing: 1,
        exhausted: true,
    });
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(gate.revealed_digest.is_some());

    let asked = h.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].unit, UNIT);
    assert_eq!(asked[0].source, "py");
    assert_eq!(asked[0].revision, "orig-1");
    assert_eq!(asked[0].minimum, 30);
    assert_eq!(varied(&asked[0]), ids(&[1, 2]));
    assert!(asked[0].known_ids.is_superset(&ids(&[1, 2, 3])));

    assert_eq!(ran_sealed(&h, &gate), ids(&[10, 11, 12]));
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["batch_size"], 3);
    assert_eq!(
        report["batches"],
        json!([{"made_from": "start", "count": 3, "failed": 2, "changing": 1, "exhausted": true}])
    );
    assert!(report.get("remaining").is_none(), "{report}");

    // What a gate revealed is never made again.
    h.gate_again();
    let known = h.asked().pop().unwrap().known_ids;
    assert!(known.is_superset(&ids(&[1, 2, 3, 10, 11, 12])));
}

#[test]
fn added_inputs_get_a_batch_of_their_own() {
    let h = Calc::new(&[1, 2]);
    h.returns(3, 30);
    h.add(&[3]).unwrap();
    h.queue(entries(&h, &[10]));
    h.queue(entries(&h, &[20]));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);

    let asked = h.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(varied(&asked[0]), ids(&[1, 2]));
    assert_eq!(varied(&asked[1]), ids(&[3]));
    assert_eq!(asked[1].minimum, asked[0].minimum);
    assert_eq!(ran_sealed(&h, &gate), ids(&[10, 20]));
    let report = sealed(&h, &gate);
    assert_eq!(report["batch_size"], 2);
    assert_eq!(origins(&report), ["added", "start"]);
}

#[test]
fn a_batch_is_stored_before_the_target_runs_it() {
    let h = Calc::new(&[1]);
    h.queue(entries(&h, &[10]));
    h.dies_on.borrow_mut().insert(id(10));
    let died = catch_unwind(AssertUnwindSafe(|| h.gate()));
    assert!(died.is_err() && target_ran(&h, 10));

    h.dies_on.borrow_mut().clear();
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(h.asked().len(), 1);
    assert_eq!(ran_sealed(&h, &gate), ids(&[10]));
    assert_eq!(sealed(&h, &gate)["batch_size"], 1);
}

#[test]
fn a_gate_event_that_is_not_committed_keeps_the_batch() {
    let h = Calc::new(&[1]);
    h.queue(entries(&h, &[10]));
    h.store.0.borrow_mut().fail_gate_commit = true;
    assert!(h.kernel().gate(unit()).is_err());
    assert!(target_ran(&h, 10));

    h.store.0.borrow_mut().fail_gate_commit = false;
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(h.asked().len(), 1);
    assert_eq!(ran_sealed(&h, &gate), ids(&[10]));
}

#[test]
fn revealed_inputs_are_gone_even_when_their_stored_batch_was_not_removed() {
    let h = Calc::new(&[1]);
    h.stored(entries(&h, &[10, 11]));
    let before = h.store.0.borrow().private.clone();
    let first = h.gate();
    assert_eq!(ran_sealed(&h, &first), ids(&[10, 11]));
    // As if the gate had stopped right after its event.
    h.store.0.borrow_mut().private = before;

    let again = h.gate_again();
    assert!(again.passed, "{:?}", again.reasons);
    assert!(ran_sealed(&h, &again).is_empty());
    assert_eq!(sealed(&h, &again)["batch_size"], 0);
}

#[test]
fn a_newer_addition_gets_another_batch_beside_the_stored_one() {
    let h = Calc::new(&[1]);
    h.returns(2, 20);
    h.returns(3, 30);
    h.add(&[2]).unwrap();
    h.queue(entries(&h, &[10]));
    h.queue(entries(&h, &[20]));
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();

    h.add(&[3]).unwrap();
    h.queue(entries(&h, &[30]));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    let asked = h.asked();
    assert_eq!(asked.len(), 3);
    assert_eq!(varied(&asked[2]), ids(&[2, 3]));
    assert!(asked[2].known_ids.is_superset(&ids(&[10, 20])));
    assert_eq!(ran_sealed(&h, &gate), ids(&[10, 20, 30]));
    let report = sealed(&h, &gate);
    assert_eq!(report["batch_size"], 3);
    assert_eq!(origins(&report), ["added", "added", "start"]);
}

#[test]
fn a_stored_input_that_was_added_meanwhile_is_not_run_as_sealed() {
    let h = Calc::new(&[1]);
    h.stored(entries(&h, &[10, 20]));
    h.add(&[10]).unwrap();
    h.queue(entries(&h, &[30]));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(ran_sealed(&h, &gate), ids(&[20, 30]));
    assert_eq!(sealed(&h, &gate)["batch_size"], 2);
}

#[test]
fn a_batch_cut_off_below_the_minimum_fails_the_gate_and_is_not_stored() {
    let h = Calc::new(&[1]);
    h.answer(cut_off(entries(&h, &[10, 11])));
    let gate = h.gate();
    assert!(!gate.passed);
    assert_eq!(gate.revealed_digest, None);
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "unavailable");
    assert_eq!(report["batch_size"], 0);
    assert_eq!(
        report["batches"],
        json!([{"made_from": "start", "count": 0, "failed": 17, "changing": 13, "exhausted": false}])
    );
    let reason = report["reason"].as_str().unwrap();
    assert!(reason.contains("17") && reason.contains("13"), "{reason}");
    assert!(!target_ran(&h, 10) && !target_ran(&h, 11));

    let next = h.gate_again();
    assert_eq!(h.asked().len(), 2);
    assert_eq!(sealed(&h, &next)["batch_size"], 0);
    assert!(!target_ran(&h, 10));
}

#[test]
fn one_batch_cut_off_keeps_the_others_of_the_same_check_unstored() {
    let h = Calc::new(&[1]);
    h.returns(2, 20);
    h.add(&[2]).unwrap();
    h.queue(entries(&h, &[10]));
    h.answer(cut_off(Vec::new()));
    let gate = h.gate();
    assert!(!gate.passed);
    assert_eq!(sealed(&h, &gate)["batch_size"], 0);
    assert!(!target_ran(&h, 10));

    h.gate_again();
    assert_eq!(h.asked().len(), 4);
    assert!(!target_ran(&h, 10));
}

#[test]
fn all_different_inputs_run_even_below_the_minimum() {
    let h = Calc::new(&[1]);
    h.queue(entries(&h, &[10, 11]));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["batch_size"], 2);
    assert_eq!(report["batches"][0]["exhausted"], true);
}

#[test]
fn inputs_that_were_all_dropped_fail_the_gate() {
    let h = Calc::new(&[1]);
    h.answer(MadeBatch {
        failed: 2,
        exhausted: true,
        ..MadeBatch::default()
    });
    let gate = h.gate();
    assert!(!gate.passed);
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "unavailable");
    assert_eq!(report["batch_size"], 0);
}

#[test]
fn nothing_to_vary_fails_only_under_an_approved_minimum() {
    let h = Calc::new(&[1]);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(h.asked().len(), 1);
    assert_eq!(sealed(&h, &gate)["status"], "unavailable");

    h.policy(1, json!({"sealed": {"batch_size": 1}}));
    let gate = h.gate();
    assert!(!gate.passed);
    assert_eq!(sealed(&h, &gate)["status"], "unavailable");
}

/// The minimum of the one request a gate makes, or `None` when it makes none.
fn minimum(h: &Calc, mode: VerificationMode) -> Option<u64> {
    h.maker.borrow_mut().asked.clear();
    gate_in(h, mode);
    let asked = h.asked();
    assert!(asked.len() <= 1);
    asked.first().map(|request| request.minimum)
}

#[test]
fn an_approved_policy_sets_the_minimum_or_turns_the_sealed_arm_off() {
    let h = Calc::new(&[1]);
    assert_eq!(minimum(&h, VerificationMode::Default), Some(30));
    assert_eq!(minimum(&h, VerificationMode::Strict), Some(60));

    h.policy(1, json!({"sealed": {"batch_size": 5}}));
    assert_eq!(minimum(&h, VerificationMode::Default), Some(5));
    assert_eq!(minimum(&h, VerificationMode::Strict), Some(10));

    h.policy(2, json!({"sealed": {"batch_size": 0}}));
    assert_eq!(minimum(&h, VerificationMode::Default), None);
    assert_eq!(minimum(&h, VerificationMode::Strict), None);
}

#[test]
fn a_tool_default_only_raises_the_minimum() {
    // (tool batch_size, tool strict_batch_size, default minimum, strict minimum)
    for (batch_size, strict_batch_size, default, strict) in [
        (Some(5), None, Some(30), Some(60)),
        (Some(50), None, Some(50), Some(100)),
        (None, Some(100), Some(30), Some(100)),
        (None, Some(10), Some(30), Some(60)),
        (Some(0), None, None, Some(60)),
    ] {
        let h = Calc::new(&[1]);
        *h.default_policy.borrow_mut() = Some(ToolPolicyDefaults {
            sealed: Some(ToolSealedDefaults {
                batch_size,
                strict_batch_size,
            }),
            ..ToolPolicyDefaults::default()
        });
        let case = format!("{batch_size:?} {strict_batch_size:?}");
        assert_eq!(minimum(&h, VerificationMode::Default), default, "{case}");
        assert_eq!(minimum(&h, VerificationMode::Strict), strict, "{case}");
    }
}

#[test]
fn a_separate_gate_runs_what_reproduce_stored_and_makes_nothing() {
    let h = Calc::new(&[1]);
    h.stored(entries(&h, &[10]));
    h.queue(entries(&h, &[11]));
    h.original_runs.borrow_mut().clear();
    let gate = separate_gate(&h, VerificationMode::Default);
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(h.asked().len(), 1);
    assert!(h.original_runs.borrow().is_empty());
    assert_eq!(ran_sealed(&h, &gate), ids(&[10]));
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["batch_size"], 1);
}

#[test]
fn a_separate_gate_with_nothing_stored_is_unavailable_but_passes() {
    let h = Calc::new(&[1]);
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();
    let asked = h.asked().len();
    h.queue(entries(&h, &[10]));
    let gate = separate_gate(&h, VerificationMode::Default);
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(h.asked().len(), asked);
    assert_eq!(sealed(&h, &gate)["status"], "unavailable");
    assert!(!target_ran(&h, 10));
}

#[test]
fn a_separate_gate_fails_when_the_stored_batch_is_below_the_minimum() {
    let h = Calc::new(&[1]);
    h.policy(1, json!({"sealed": {"batch_size": 1}}));
    h.answer(MadeBatch {
        entries: entries(&h, &[10, 11]),
        ..MadeBatch::default()
    });
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();
    // The policy raises the minimum, and this gate cannot make more.
    h.policy(2, json!({"sealed": {"batch_size": 3}}));
    let gate = separate_gate(&h, VerificationMode::Default);
    assert!(!gate.passed);
    assert_eq!(gate.revealed_digest, None);
    assert!(!target_ran(&h, 10));
    assert_eq!(h.asked().len(), 1);
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "unavailable");
    assert_eq!(report["batch_size"], 0);
    assert!(
        gate.reasons.iter().any(|r| r.contains("reproduce")),
        "{:?}",
        gate.reasons
    );
}

#[test]
fn reproduce_reuses_the_stored_batch() {
    let h = Calc::new(&[1]);
    h.stored(entries(&h, &[10]));
    h.stored(entries(&h, &[11]));
    assert_eq!(h.asked().len(), 1);
    let gate = h.gate();
    assert_eq!(ran_sealed(&h, &gate), ids(&[10]));
}

#[test]
fn reproduce_fails_without_an_event_when_too_few_inputs_are_left() {
    let h = Calc::new(&[1]);
    let events = h.events().len();
    h.answer(cut_off(entries(&h, &[10])));
    let err = h.kernel().reproduce(UNIT.into(), None, None).unwrap_err();
    assert!(err.message.contains("17"), "{err}");
    assert!(err.message.contains("13"), "{err}");

    h.answer(MadeBatch {
        changing: 2,
        exhausted: true,
        ..MadeBatch::default()
    });
    assert!(h.kernel().reproduce(UNIT.into(), None, None).is_err());
    assert_eq!(h.events().len(), events);
    assert_eq!(h.asked().len(), 2);
}

#[test]
fn an_agent_gate_makes_and_runs_batches() {
    let h = Calc::new(&[1]);
    h.queue(entries(&h, &[10]));
    assert!(ata_kernel::agent_gate_response(&h.agent_kernel().gate(unit()).unwrap()).passed);
    assert_eq!(h.asked().len(), 1);
    assert!(target_ran(&h, 10));
}

#[test]
fn an_agent_sees_no_stored_input() {
    let h = Calc::new(&[1]);
    h.stored(entries(&h, &[10]));
    let hidden = id(10);
    assert_eq!(h.agent_sees(), ids(&[1]));
    let status = h
        .agent_kernel()
        .agent_status(StatusRequest { unit: None })
        .unwrap();
    assert!(!format!("{status:?}").contains(&hidden), "{status:?}");
    // A stored input looks like any unknown one.
    let reply = |n: i64| {
        let message = h.propose_removal(&[n]).unwrap_err().message;
        message.replace(&id(n), "INPUT")
    };
    assert_eq!(reply(10), reply(99));

    h.target_out.borrow_mut().insert(id(1), -1);
    let failed = ata_kernel::agent_gate_response(&h.agent_kernel().gate(unit()).unwrap());
    assert!(!format!("{failed:?}").contains(&hidden), "{failed:?}");

    h.target_out.borrow_mut().insert(id(1), 10);
    h.bump_target();
    assert!(ata_kernel::agent_gate_response(&h.agent_kernel().gate(unit()).unwrap()).passed);
    assert_eq!(h.asked().len(), 1);
    assert!(h.agent_sees().contains(&hidden));
}

#[test]
fn a_maker_answer_that_cannot_be_used_is_a_side_failure_and_is_not_stored() {
    let repeated: fn(&Calc) -> Vec<SealedEntry> = |h| entries(h, &[10, 1]);
    let unobserved: fn(&Calc) -> Vec<SealedEntry> = |h| {
        let mut made = entries(h, &[10, 11]);
        made[1].observations.clear();
        made
    };
    for bad in [repeated, unobserved] {
        let h = Calc::new(&[1]);
        let events = h.events().len();
        h.queue(bad(&h));
        let err = h.kernel().reproduce(UNIT.into(), None, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::SideFailure, "{err}");
        assert_eq!(h.events().len(), events);

        h.queue(bad(&h));
        match h.kernel().gate(unit()) {
            Ok(gate) => assert!(!gate.event.passed),
            Err(err) => assert_eq!(err.code, ErrorCode::SideFailure, "{err}"),
        }
        assert!(!target_ran(&h, 10));

        let next = h.gate_again();
        assert_eq!(h.asked().len(), 3);
        assert_eq!(sealed(&h, &next)["batch_size"], 0);
        assert!(!target_ran(&h, 10));
    }
}

#[test]
fn reproduce_makes_enough_for_a_strict_gate_and_tops_up_after_a_policy() {
    let h = Calc::new(&[1]);
    let enough = |inputs: &[i64]| MadeBatch {
        entries: entries(&h, inputs),
        ..MadeBatch::default()
    };
    h.policy(1, json!({"sealed": {"batch_size": 1}}));
    h.answer(enough(&[10, 11]));
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();
    assert_eq!(h.asked()[0].minimum, 2);

    h.policy(2, json!({"sealed": {"batch_size": 2}}));
    h.answer(enough(&[12, 13]));
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();
    assert_eq!(h.asked()[1].minimum, 2);
    let gate = separate_gate(&h, VerificationMode::Strict);
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(ran_sealed(&h, &gate), ids(&[10, 11, 12, 13]));
}

#[test]
fn a_tiny_input_space_that_earlier_gates_used_up_does_not_fail() {
    // The one other candidate fails on the original every time.
    let rest = |entries| MadeBatch {
        entries,
        failed: 1,
        exhausted: true,
        ..MadeBatch::default()
    };
    for policy in [None, Some(json!({"sealed": {"batch_size": 1}}))] {
        let h = Calc::new(&[1]);
        if let Some(policy) = policy {
            h.policy(1, policy);
        }
        h.answer(rest(entries(&h, &[10])));
        let first = h.gate();
        assert!(first.passed, "{:?}", first.reasons);
        assert_eq!(ran_sealed(&h, &first), ids(&[10]));

        for _ in 0..2 {
            h.answer(rest(Vec::new()));
            let next = h.gate_again();
            assert!(next.passed, "{:?}", next.reasons);
            assert_eq!(next.revealed_digest, None);
            let report = sealed(&h, &next);
            assert_eq!(report["status"], "unavailable");
            assert_eq!(report["batch_size"], 0);
            let reason = report["reason"].as_str().unwrap();
            assert!(reason.contains("already tried"), "{reason}");
        }

        // A gate without the original learns it from `reproduce`.
        h.answer(rest(Vec::new()));
        let mut kernel = h.kernel();
        let reproduced = kernel.reproduce(UNIT.into(), None, None).unwrap();
        assert!(reproduced.sealed_unavailable.is_some());
        let separate = separate_gate(&h, VerificationMode::Default);
        assert!(separate.passed, "{:?}", separate.reasons);
        assert_eq!(sealed(&h, &separate)["status"], "unavailable");
        assert_eq!(h.asked().len(), 4);

        // The revealed input still counts.
        h.target_out.borrow_mut().insert(id(10), -1);
        h.bump_target();
        assert!(!h.gate().passed);
    }
}

#[test]
fn a_new_requirement_is_neither_made_nor_run_as_sealed() {
    let h = Calc::new(&[1]);
    h.stored(entries(&h, &[10, 11]));
    let rules = json!({"required": {
        "category": "new-requirement",
        "selector": {"scenario": id(10), "path": "after-call:$"},
        "expected": {"result": {"ok": 100}}
    }});
    let proposal = h.propose_contract(rules, &[10]).unwrap();
    h.decide(&proposal, true).unwrap();
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(ran_sealed(&h, &gate), ids(&[11]));
    h.gate_again();
    assert!(h.asked().pop().unwrap().known_ids.contains(&id(10)));
}

#[test]
fn generators_get_an_independent_batch_without_thinning_start_or_added() {
    let h = Calc::new(&[1]);
    h.add(&[2]).unwrap();
    h.set_generators(true);
    h.queue(entries(&h, &[10, 11]));
    h.queue(entries(&h, &[20, 21]));
    h.queue(entries(&h, &[30, 31]));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);

    let asked = h.asked();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0].made_from, MadeFrom::Start);
    assert_eq!(varied(&asked[0]), ids(&[1]));
    assert_eq!(asked[1].made_from, MadeFrom::Added);
    assert_eq!(varied(&asked[1]), ids(&[2]));
    assert_eq!(asked[2].made_from, MadeFrom::Generator);
    assert!(asked[2].inputs.is_empty());
    assert!(
        asked[2]
            .known_ids
            .is_superset(&ids(&[1, 2, 10, 11, 20, 21]))
    );

    assert_eq!(ran_sealed(&h, &gate), ids(&[10, 11, 20, 21, 30, 31]));
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["batch_size"], 6);
    assert_eq!(origins(&report), vec!["added", "generator", "start"]);
}

#[test]
fn generator_batch_runs_even_when_start_inputs_cannot_be_varied() {
    let h = Calc::new(&[1]);
    h.set_generators(true);
    // Start batch cannot vary anything; generator batch still produces sealed inputs.
    h.queue(Vec::new());
    h.queue(entries(&h, &[40, 41]));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(ran_sealed(&h, &gate), ids(&[40, 41]));
    let report = sealed(&h, &gate);
    assert_eq!(report["status"], "pass");
    assert_eq!(report["batch_size"], 2);
    assert_eq!(origins(&report), vec!["generator"]);
}
