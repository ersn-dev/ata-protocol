//! `Kernel::latest_gate` and `Kernel::units_at_rest`: the stored answer, why it is stale, and that
//! asking runs nothing and writes nothing.

use ata_kernel::{LatestGate, UnitAtRest};
use ata_types::api::*;
use ata_types::json::serde_json::json;
use ata_types::sealed::BaselineKind;

use crate::support::{Calc, id, sealed_entry, unit};

fn latest(h: &Calc) -> LatestGate {
    h.kernel().latest_gate(unit()).unwrap().expect("a gate")
}

fn at_rest(h: &Calc) -> UnitAtRest {
    let units = h.agent_kernel().units_at_rest(StatusRequest { unit: None });
    units.unwrap().remove(0)
}

#[test]
fn the_latest_gate_is_read_without_running_or_writing_anything() {
    let h = Calc::new(&[1, 2]);
    assert!(h.kernel().latest_gate(unit()).unwrap().is_none());
    h.returns(10, 100);
    h.queue(vec![sealed_entry(10, 100, BaselineKind::Reproduced)]);
    let gate = h.kernel().gate(unit()).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);

    let before = (
        h.original_runs.borrow().len(),
        h.target_runs.borrow().len(),
        *h.asked_revisions.borrow(),
        h.events().len(),
        h.store.0.borrow().private.clone(),
        h.asked().len(),
    );
    let latest = latest(&h);
    assert!(latest.is_current(), "{:?}", latest.stale_reasons);
    assert_eq!(latest.response.event, gate.event);
    let points = |report: Option<ata_types::compare::CompareReport>| report.unwrap().points.len();
    assert_eq!(points(latest.response.comparison), 2);
    assert_eq!(points(latest.response.sealed_comparison), 1);
    let unit = at_rest(&h);
    assert!(unit.recorded && unit.problems.is_empty(), "{unit:?}");
    assert!(unit.gate.unwrap().is_current());
    let after = (
        h.original_runs.borrow().len(),
        h.target_runs.borrow().len(),
        *h.asked_revisions.borrow(),
        h.events().len(),
        h.store.0.borrow().private.clone(),
        h.asked().len(),
    );
    assert_eq!(after, before);
}

#[test]
fn a_gate_is_never_current_when_something_changed_or_could_have() {
    let h = Calc::new(&[1, 2]);
    h.gate();
    assert!(latest(&h).is_current());

    h.bump_target();
    let changed = latest(&h);
    assert_eq!(
        changed.stale_reasons,
        ["target revision changed since gate"]
    );
    assert!(!changed.target_unknown);
    // What lies on disk before a build says nothing, so no change is claimed either.
    *h.needs_program.borrow_mut() = true;
    let unknown = latest(&h);
    assert!(unknown.stale_reasons.is_empty() && unknown.target_unknown);
    assert!(!unknown.is_current());

    let h = Calc::new(&[1, 2]);
    h.gate();
    h.add(&[3]).unwrap();
    assert_eq!(latest(&h).stale_reasons, ["baseline changed since gate"]);
}

#[test]
fn a_unit_at_rest_names_a_changed_original_and_the_hidden_count() {
    let h = Calc::new(&[1, 2]);
    h.policy(1, json!({"hidden_count": 1}));
    h.gate();
    let unit = at_rest(&h);
    assert_eq!((unit.hidden_count, unit.problems.len()), (1, 0));

    h.orig_rev.borrow_mut().push_str("-changed");
    let unit = at_rest(&h);
    assert!(unit.recorded);
    assert!(
        unit.problems[0].starts_with("the original changed since it was recorded"),
        "{unit:?}"
    );
    let gate = unit.gate.unwrap();
    assert!(!gate.is_current());
    // Neither text names an input, which could be the hidden one.
    let texts = [unit.problems, gate.stale_reasons].concat().join(" ");
    assert!([1, 2].iter().all(|&n| !texts.contains(&id(n))), "{texts}");
}
