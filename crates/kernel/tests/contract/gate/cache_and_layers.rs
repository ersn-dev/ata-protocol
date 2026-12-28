//! Contract tests for cached gates, `--again` rerun rules, undecided-exclusion Phase 1
//! continuation, revealed sealed arm exposure, and `--env separate` with decision modes (#180).

use std::collections::BTreeMap;

use ata_kernel::GateCacheOutcome;
use ata_types::api::*;
use ata_types::decisions::{AcceptedBy, DecisionMode};
use ata_types::json::serde_json::json;
use ata_types::sealed::BaselineKind;
use ata_types::state::Event;

use crate::support::{Calc, UNIT, id, sealed_entry, unit};
use crate::{Harness, contract, multi_id, report_object};

fn sealed(h: &Calc, n: i64) -> ata_types::sealed::SealedEntry {
    h.returns(n, n * 10);
    sealed_entry(n, n * 10, BaselineKind::Reproduced)
}

fn separate_options(again: bool) -> GateOptions {
    GateOptions {
        env: GateEnvironment::Separate,
        mode: VerificationMode::Default,
        again,
        isolation: ExecutionIsolation {
            method: IsolationMethod::Separate,
            original_absent_checked: true,
        },
        original_present_paths: Vec::new(),
        copy_scan: None,
    }
}

#[test]
fn undecided_exclusion_still_runs_phase_1_comparison_and_skips_sealed() {
    let mut h = Harness::new();
    h.record();
    // Propose an exclusion for the changing original field, but leave it undecided.
    let _undecided = h
        .propose_contract(&contract(
            1,
            json!({
                "req-id": {
                    "category": "excluded",
                    "selector": {"scenario": multi_id(), "path": "rejected:$.result.ok{\"id\"}"}
                }
            }),
        ))
        .unwrap();
    // Original now returns a different request id -> baseline reproduction fails.
    h.original
        .borrow_mut()
        .insert("rejected".into(), (500, "req-9".into()));

    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(gate.outputs_total > 0);
    assert!(gate.comparison.is_some());
    assert_eq!(gate.sealed.status, "not-run");
    assert!(gate.sealed_comparison.is_none());

    let report = report_object(&h, &gate.event);
    assert_eq!(report["kernel_checks"]["baseline_reproduction"], "fail");
    assert_eq!(report["independence"]["sealed"]["status"], "not-run");
}

#[test]
fn cached_gate_reuses_unchanged_verdict_and_preserves_visible_and_sealed_arms() {
    let h = Calc::new(&[1, 2]);
    let e10 = sealed(&h, 10);
    h.queue(vec![e10.clone()]);

    let mut kernel = h.kernel();
    let first = kernel
        .gate_with_options(UNIT.into(), GateOptions::default())
        .unwrap();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    assert!(!first.cached);
    assert!(!first.rerun_refused);
    assert_eq!(first.runs, 1);
    assert_eq!(first.forced_runs, 0);
    assert!(first.comparison.is_some());
    assert!(first.sealed_comparison.is_some());
    let gate_events_after_first = h
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::Gate(_)))
        .count();
    assert_eq!(gate_events_after_first, 1);

    // Second call with nothing changed returns cached response without appending a GateEvent.
    let second = kernel
        .gate_with_options(UNIT.into(), GateOptions::default())
        .unwrap();
    assert!(second.cached);
    assert!(!second.rerun_refused);
    assert_eq!(second.runs, 1);
    assert_eq!(second.forced_runs, 0);
    assert_eq!(second.event, first.event);
    assert_eq!(
        second.comparison.as_ref().unwrap().points.len(),
        first.comparison.as_ref().unwrap().points.len()
    );
    let cached_sealed = second
        .sealed_comparison
        .as_ref()
        .expect("cached sealed arm");
    assert_eq!(cached_sealed.points.len(), 1);
    assert_eq!(
        cached_sealed.points[0].scenario_id,
        e10.scenario.scenario_id
    );
    let gate_events_after_second = h
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::Gate(_)))
        .count();
    assert_eq!(gate_events_after_second, 1);

    // Read-only check_gate_cache agrees.
    let cache = kernel
        .check_gate_cache(
            UNIT,
            GateEnvironment::Local,
            VerificationMode::Default,
            false,
            &[],
        )
        .unwrap();
    assert!(matches!(cache, GateCacheOutcome::Hit(resp) if resp.cached && !resp.rerun_refused));
}

#[test]
fn again_as_user_under_ask_forces_a_new_run_and_records_forced_flag() {
    let h = Calc::new(&[1, 2]);
    let mut user = h.kernel();
    let first = user
        .gate_with_options(UNIT.into(), GateOptions::default())
        .unwrap();
    assert!(first.event.passed);
    assert!(!first.event.forced);
    assert_eq!(first.runs, 1);
    assert_eq!(first.forced_runs, 0);
    assert!(h.report_json(&first.event).get("forced").is_none());

    let forced = user
        .gate_with_options(
            UNIT.into(),
            GateOptions {
                again: true,
                ..GateOptions::default()
            },
        )
        .unwrap();
    assert!(forced.event.passed);
    assert!(!forced.cached);
    assert!(!forced.rerun_refused);
    assert!(forced.event.forced);
    assert_eq!(forced.runs, 2);
    assert_eq!(forced.forced_runs, 1);
    assert_eq!(h.report_json(&forced.event)["forced"], json!(true));

    let latest = user.latest_gate(unit()).unwrap().unwrap();
    assert_eq!(latest.response.runs, 2);
    assert_eq!(latest.response.forced_runs, 1);
}

#[test]
fn again_as_agent_under_ask_is_refused_and_commits_signed_rerun_refused_event() {
    let h = Calc::new(&[1, 2]);
    let first = h.gate();
    assert!(first.passed);

    let mut agent = h.agent_kernel();
    let refused = ata_kernel::agent_gate_response(
        &agent
            .gate_with_options(
                UNIT.into(),
                GateOptions {
                    again: true,
                    ..GateOptions::default()
                },
            )
            .unwrap(),
    );
    assert!(refused.passed);
    assert!(refused.cached);
    assert!(refused.rerun_refused);
    assert_eq!(refused.runs, 1);
    assert_eq!(refused.forced_runs, 0);
    assert_eq!(refused.rerun_refused_at.len(), 1);

    let events = h.events();
    let refused_events: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::RerunRefused(ev) => Some(ev),
            _ => None,
        })
        .collect();
    assert_eq!(refused_events.len(), 1);
    assert_eq!(refused_events[0].unit, UNIT);
    assert_eq!(refused_events[0].mode, DecisionMode::Ask);
    assert_eq!(refused.rerun_refused_at[0], refused_events[0].at);

    let latest = h.kernel().latest_gate(unit()).unwrap().unwrap();
    assert_eq!(latest.response.runs, 1);
    assert_eq!(latest.response.forced_runs, 0);
    assert_eq!(latest.response.rerun_refused_at, refused.rerun_refused_at);
}

#[test]
fn again_as_agent_under_auto_and_skip_forces_a_new_run() {
    for mode in [DecisionMode::Auto, DecisionMode::Skip] {
        let h = Calc::new(&[1, 2]);
        h.kernel().set_mode(SetModeRequest { mode }).unwrap();
        let first = h.gate();
        assert!(first.passed);

        let mut agent = h.agent_kernel();
        let forced = ata_kernel::agent_gate_response(
            &agent
                .gate_with_options(
                    UNIT.into(),
                    GateOptions {
                        again: true,
                        ..GateOptions::default()
                    },
                )
                .unwrap(),
        );
        assert!(forced.passed);
        assert!(!forced.cached);
        assert!(!forced.rerun_refused);
        assert_eq!(forced.runs, 2);
        assert_eq!(forced.forced_runs, 1);
        assert!(forced.rerun_refused_at.is_empty());

        let last_gate = h
            .events()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                Event::Gate(g) => Some(g),
                _ => None,
            })
            .unwrap();
        assert!(last_gate.forced, "mode {mode:?} should mark gate forced");
    }
}

#[test]
fn changed_target_runs_normally_with_forced_false_even_when_again_is_true() {
    for mode in [DecisionMode::Ask, DecisionMode::Auto, DecisionMode::Skip] {
        let h = Calc::new(&[1, 2]);
        h.kernel().set_mode(SetModeRequest { mode }).unwrap();
        assert!(h.gate().passed);

        // Target revision changes -> gate must run normally (not forced) in every mode,
        // even on the agent channel with `again: true`.
        h.bump_target();
        let agent = ata_kernel::agent_gate_response(
            &h.agent_kernel()
                .gate_with_options(
                    UNIT.into(),
                    GateOptions {
                        again: true,
                        ..GateOptions::default()
                    },
                )
                .unwrap(),
        );
        assert!(agent.passed);
        assert!(!agent.cached);
        assert!(!agent.rerun_refused);
        assert_eq!(agent.runs, 2);
        assert_eq!(agent.forced_runs, 0);

        let last_gate = h
            .events()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                Event::Gate(g) => Some(g),
                _ => None,
            })
            .unwrap();
        assert!(!last_gate.forced, "changed input must not set forced=true");
        assert!(h.report_json(&last_gate).get("forced").is_none());
    }
}

#[test]
fn gate_response_exposes_revealed_sealed_arm_with_accepted_differences_and_never_hidden_points() {
    let h = Calc::new(&[1, 2, 3]);
    h.policy(1, json!({"hidden_count": 1, "sealed": {"batch_size": 1}}));
    // Contract allows differing output on every input so sealed arm also has an accepted diff.
    let proposal = h
        .propose_contract(
            json!({
                "allow-result": {
                    "category": "may-differ",
                    "selector": {"path": "after-call:$.result.ok"}
                }
            }),
            &[],
        )
        .unwrap();
    h.decide(&proposal, true).unwrap();

    let e10 = sealed(&h, 10);
    h.target_out.borrow_mut().insert(id(10), 999);
    h.queue(vec![e10.clone()]);

    let gate = h.kernel().gate(unit()).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);

    // Revealed sealed arm is present with its accepted difference.
    let sealed_cmp = gate
        .sealed_comparison
        .as_ref()
        .expect("sealed_comparison present");
    assert_eq!(sealed_cmp.arm_kind, "sealed");
    assert_eq!(sealed_cmp.points.len(), 1);
    assert_eq!(sealed_cmp.points[0].scenario_id, e10.scenario.scenario_id);
    assert_eq!(
        sealed_cmp.points[0].outcomes[0].status.as_str(),
        "differs-as-allowed"
    );
    assert_eq!(
        sealed_cmp.points[0].outcomes[0].accepted_by,
        Some(AcceptedBy::User)
    );

    // Hidden arm appears only as summary counts, never as points in visible/sealed comparisons.
    let visible_ids: Vec<_> = gate
        .comparison
        .as_ref()
        .unwrap()
        .points
        .iter()
        .map(|p| p.scenario_id.as_str())
        .collect();
    assert_eq!(visible_ids.len(), 2);
    let hidden_arm = gate.arms.iter().find(|a| a.kind == "hidden").unwrap();
    assert_eq!(hidden_arm.total, 2);
    assert_eq!(hidden_arm.matched, 2);
    assert!(gate.hidden_differences.is_some());
}

#[test]
fn separate_env_with_decision_modes_reuses_reproduce_invalidates_on_removal_and_caches() {
    let h = Calc::new(&[1, 2, 3]);
    let e10 = sealed(&h, 10);
    h.queue(vec![e10]);
    h.kernel().reproduce(UNIT.into(), None, None).unwrap();

    // Auto mode accepts set-contract without invalidating reproduce, and separate gate reports
    // mode-accepted differences.
    h.kernel()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    h.target_out.borrow_mut().insert(id(1), 999);
    let _contract_prop = h
        .propose_contract(
            json!({
                "allow-one": {
                    "category": "may-differ",
                    "selector": {"scenario": id(1), "path": "after-call:$.result.ok"}
                }
            }),
            &[],
        )
        .unwrap();

    let first = h
        .kernel()
        .gate_with_options(UNIT.into(), separate_options(false))
        .unwrap();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    assert!(!first.cached);
    assert_eq!(first.execution_isolation.method, IsolationMethod::Separate);
    assert_eq!(
        first.decisions.differences,
        Some(BTreeMap::from([(AcceptedBy::Auto, 1)]))
    );

    // Second separate gate with nothing changed hits cache.
    let cached = h
        .kernel()
        .gate_with_options(UNIT.into(), separate_options(false))
        .unwrap();
    assert!(cached.cached);
    assert_eq!(cached.runs, 1);
    assert_eq!(cached.decisions.differences, first.decisions.differences);

    // Under ask mode, agent --again on separate gate is refused; user --again forces a run.
    h.kernel()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Ask,
        })
        .unwrap();
    let refused = ata_kernel::agent_gate_response(
        &h.agent_kernel()
            .gate_with_options(UNIT.into(), separate_options(true))
            .unwrap(),
    );
    assert!(refused.cached);
    assert!(refused.rerun_refused);
    assert_eq!(refused.rerun_refused_at.len(), 1);

    let forced = h
        .kernel()
        .gate_with_options(UNIT.into(), separate_options(true))
        .unwrap();
    assert!(forced.event.passed, "{:?}", forced.event.reasons);
    assert!(!forced.cached);
    assert!(forced.event.forced);
    assert_eq!(forced.runs, 2);
    assert_eq!(forced.forced_runs, 1);

    // Skip-accepted remove-inputs changes the active baseline digest, invalidating reproduce
    // so a separate gate fails until reproduce is run again.
    h.kernel()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Skip,
        })
        .unwrap();
    h.propose_removal(&[3]).unwrap();
    let invalidated = h
        .kernel()
        .gate_with_options(UNIT.into(), separate_options(false))
        .unwrap();
    assert!(!invalidated.event.passed);
    assert!(
        invalidated
            .event
            .reasons
            .iter()
            .any(|r| r.contains("separate gate requires a trusted reproduce event")),
        "{:?}",
        invalidated.event.reasons
    );
}
