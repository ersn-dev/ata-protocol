//! What `Kernel::hidden_view` shows the user of the hidden part of the latest gate.

use std::collections::BTreeSet;

use ata_kernel::{HiddenFound, HiddenPart, HiddenView};
use ata_types::api::{ErrorCode, UnitRequest};
use ata_types::json::serde_json::json;
use ata_types::policy::POLICY_SCHEMA;
use ata_types::sealed::BaselineKind;

use crate::support::{Calc, id, sealed_entry, unit};
use crate::{Harness, UNIT};

fn view(h: &Calc) -> HiddenView {
    h.kernel().hidden_view(unit()).unwrap()
}

fn part(view: HiddenView) -> HiddenPart {
    match view.found {
        HiddenFound::Part(part) => part,
        other => panic!("expected the hidden part, got {other:?}"),
    }
}

/// A unit with one hidden input of three.
fn hiding() -> Calc {
    let h = Calc::new(&[1, 2, 3]);
    h.policy(1, json!({"hidden_count": 1}));
    h
}

#[test]
fn the_user_sees_the_hidden_inputs_and_results_and_nothing_runs() {
    let h = hiding();
    for n in 1..=3 {
        h.target_out.borrow_mut().insert(id(n), 99);
    }
    h.queue(vec![sealed_entry(10, 100, BaselineKind::Reproduced)]);
    assert!(!h.gate().passed);

    let before = (
        h.original_runs.borrow().len(),
        h.target_runs.borrow().len(),
        *h.asked_revisions.borrow(),
        h.events().len(),
        h.store.0.borrow().private.clone(),
    );
    let seen = view(&h);
    let after = (
        h.original_runs.borrow().len(),
        h.target_runs.borrow().len(),
        *h.asked_revisions.borrow(),
        h.events().len(),
        h.store.0.borrow().private.clone(),
    );
    assert_eq!(after, before);
    assert!(seen.stale_reasons.is_empty(), "{:?}", seen.stale_reasons);
    assert!(!seen.target_unknown);

    let part = part(seen);
    assert!(!part.passed);
    let shown: BTreeSet<_> = part
        .scenarios
        .iter()
        .map(|s| s.scenario_id.clone())
        .collect();
    assert_eq!(shown.len(), 1);
    // Exactly what the agent does not see: never an input the sealed batch holds.
    let visible = h.agent_sees();
    assert!(shown.is_disjoint(&visible));
    assert!(!shown.contains(&id(10)));
    assert!((1..=3).any(|n| shown.contains(&id(n))));
    let report = part.report.expect("the hidden inputs ran");
    let ran: BTreeSet<_> = report
        .points
        .iter()
        .map(|p| p.scenario_id.clone())
        .collect();
    assert_eq!(ran, shown);
    assert!(
        report.points[0]
            .outcomes
            .iter()
            .any(|o| !o.differences.is_empty())
    );
}

#[test]
fn an_agent_is_refused() {
    let h = hiding();
    h.gate();
    let error = h.agent_kernel().hidden_view(unit()).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[test]
fn it_says_why_there_is_nothing_to_show() {
    let h = hiding();
    assert!(matches!(view(&h).found, HiddenFound::NoGate));

    let h = Calc::new(&[1, 2]);
    h.gate();
    assert!(matches!(view(&h).found, HiddenFound::NothingHidden));

    let h = hiding();
    h.gate();
    let mut data = h.store.0.borrow_mut();
    data.private.retain(|key, _| !key.starts_with("gate-"));
    drop(data);
    assert!(matches!(view(&h).found, HiddenFound::NotHere));
}

#[test]
fn a_stale_gate_is_shown_as_stale() {
    let h = hiding();
    h.gate();
    h.bump_target();
    let seen = view(&h);
    assert_eq!(seen.stale_reasons, ["target revision changed since gate"]);
    assert!(!part(seen).scenarios.is_empty());

    *h.needs_program.borrow_mut() = true;
    assert!(view(&h).target_unknown);
}

#[test]
fn a_gate_that_ended_before_running_them_has_no_results() {
    let mut h = Harness::new();
    h.record();
    let policy = json!({
        "schema": POLICY_SCHEMA,
        "unit": UNIT,
        "revision": 1,
        "hidden_count": 1,
    });
    let proposal = h.propose_policy(&policy.to_string()).unwrap();
    h.approve(&proposal);
    h.prepare_fails.set(true);
    assert!(!h.gate().event.passed);
    let request = UnitRequest { unit: UNIT.into() };
    let part = part(h.kernel.hidden_view(request).unwrap());
    assert!(part.report.is_none());
    assert_eq!(part.scenarios.len(), 1);
}
