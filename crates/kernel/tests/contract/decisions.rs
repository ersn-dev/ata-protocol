//! Decision modes: which proposals take effect without the user, and what reports still show of
//! them (state-and-trust §6.4 and §8, verification §4.5).

use std::collections::{BTreeMap, BTreeSet};

use ata_types::decisions::{AcceptedBy, DecisionMode, Decisions};
use ata_types::json::serde_json::Value as Json;
use ata_types::policy::{CheckScenarios, POLICY_SCHEMA, ToolCheckerSpec};
use ata_types::sealed::BaselineKind;
use ata_types::sides::ComponentIdentity;

use crate::reviewed;
use crate::support::{Calc, UNIT, id, scenario, sealed_entry, unit};
use crate::*;

const PATH: &str = "after-call:$.result.ok";

fn set_mode(h: &Calc, mode: DecisionMode) -> SetModeResponse {
    h.kernel().set_mode(SetModeRequest { mode }).unwrap()
}

struct Proposed {
    id: String,
    mode: Option<DecisionMode>,
    rejected_before: Option<String>,
}

/// Propose a contract as an agent.
fn propose(h: &Calc, revision: u64, rules: Json) -> Proposed {
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1", "unit": UNIT, "revision": revision,
        "compare": {"key_order": true, "messages": true}, "rules": rules,
    });
    let response = h
        .agent_kernel()
        .propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: contract.to_string(),
            reason: "cannot be ported".into(),
        })
        .unwrap();
    Proposed {
        id: response.proposal.id,
        mode: response.decision.and_then(|d| d.mode),
        rejected_before: response.rejected_before,
    }
}

fn propose_policy(h: &Calc, revision: u64, members: Json) -> ProposeResponse {
    let mut policy = json!({"schema": POLICY_SCHEMA, "unit": UNIT, "revision": revision});
    for (name, value) in members.as_object().unwrap() {
        policy[name] = value.clone();
    }
    h.kernel()
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy.to_string(),
            reason: "too strict".into(),
        })
        .unwrap()
}

/// Make the one proposal of kind `action` that `Calc::new(&[1, 2, 3])` starts with, as `p-1`.
fn ask_for(h: &Calc, action: Action) {
    match action {
        Action::SetContract => drop(propose(h, 1, json!({"one": may_differ(1)}))),
        Action::SetPolicy => drop(propose_policy(h, 1, json!({"hidden_count": 1}))),
        Action::RemoveInputs => drop(h.propose_removal(&[1]).unwrap()),
        Action::ReRecord => {
            *h.orig_rev.borrow_mut() = "orig-2".into();
            h.record();
        }
    }
}

const ACTIONS: [Action; 4] = [
    Action::SetContract,
    Action::SetPolicy,
    Action::RemoveInputs,
    Action::ReRecord,
];

/// Leave the log as it was when the kernel stopped after `events` lines.
fn stopped_after(h: &Calc, events: usize) {
    let mut data = h.store.0.borrow_mut();
    data.log.truncate(events);
    data.pin = data.log.last().map(LogEvent::head);
}

fn may_differ(n: i64) -> Json {
    json!({"category": "may-differ", "selector": {"scenario": id(n), "path": PATH}})
}

/// The `decisions` of a gate report, checked by the schema and the conforming reader.
fn reported(h: &Calc, gate: &GateEvent) -> Decisions {
    let report = h.report_json(gate);
    evidence_validator().validate(&report).unwrap();
    report["decisions"].to_string().parse().unwrap()
}

fn listed(decisions: &Decisions) -> Vec<(&str, AcceptedBy)> {
    decisions
        .accepted
        .iter()
        .map(|entry| (entry.proposal.as_str(), entry.accepted_by))
        .collect()
}

/// The outcomes of input `n` in the visible arm of a gate report.
fn outcomes(h: &Calc, gate: &GateEvent, n: i64) -> Vec<Json> {
    let report = h.report_json(gate);
    let points = report["arms"][0]["points"].as_array().unwrap();
    let point = points.iter().find(|p| p["scenario_id"] == id(n)).unwrap();
    point["outcomes"].as_array().unwrap().clone()
}

#[test]
fn whatever_rule_accepts_a_difference_the_report_still_lists_it() {
    let rules = [
        ("differs-as-allowed", may_differ(1)),
        (
            "excluded",
            json!({"category": "excluded", "selector": {"scenario": id(1), "path": PATH}}),
        ),
        (
            "meets-new-expectation",
            json!({"category": "must-change", "selector": {"scenario": id(1), "path": PATH},
                   "expected": {"result": {"ok": 99}}}),
        ),
    ];
    for (status, rule) in rules {
        let h = Calc::new(&[1, 2]);
        h.target_out.borrow_mut().insert(id(1), 99);
        assert!(!h.gate().passed);
        assert!(set_mode(&h, DecisionMode::Auto).accepted.is_empty());
        let proposal = propose(&h, 1, json!({ "off": rule }));
        assert_eq!(proposal.mode, Some(DecisionMode::Auto), "{status}");

        let gate = h.gate();
        assert!(gate.passed, "{status}: {:?}", gate.reasons);
        let outcome = &outcomes(&h, &gate, 1)[0];
        assert_eq!(outcome["status"], status);
        assert_eq!(outcome["accepted_by"], "auto");
        assert_eq!(
            outcome["differences"],
            json!([{"path": PATH, "kind": "value", "expected": "10", "actual": "99"}])
        );
        let decisions = reported(&h, &gate);
        assert_eq!(decisions.mode, DecisionMode::Auto);
        assert_eq!(listed(&decisions), [("p-1", AcceptedBy::Auto)]);
        assert_eq!(
            decisions.differences,
            Some(BTreeMap::from([(AcceptedBy::Auto, 1)]))
        );
        let changes = decisions.accepted[0].changes.as_deref().unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(
            changes[0].starts_with(r#"added rule "off": "#) && changes[0].contains(PATH),
            "{changes:?}"
        );
    }
}

#[test]
fn a_relaxed_setting_lists_the_differences_it_hides() {
    let mut h = Harness::new();
    h.original
        .borrow_mut()
        .insert("rejected".into(), (-1, "no such key".into()));
    h.set_target("rejected", -1, "missing key");
    h.record();
    assert!(!h.gate().event.passed);
    h.kernel
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    h.propose_contract(&contract(1, json!({}))).unwrap();
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(
        gate.decisions.accepted[0].changes.as_deref().unwrap(),
        ["relaxed: error messages are no longer compared"]
    );
    let expected = BTreeMap::from([(AcceptedBy::Auto, 1)]);
    assert_eq!(gate.decisions.differences, Some(expected));
    let report = report_object(&h, &gate.event);
    let points = report["arms"][0]["points"].as_array().unwrap();
    let point = points.iter().find(|p| p["point"] == "rejected").unwrap();
    let outcome = &point["outcomes"][0];
    assert_eq!(
        (&outcome["status"], &outcome["accepted_by"]),
        (&json!("match"), &json!("auto"))
    );
    assert_eq!(outcome["differences"][0]["actual"], r#""missing key""#);
}

#[test]
fn a_relaxed_setting_that_hides_a_missed_expectation_is_named() {
    let mut h = Harness::new();
    let fails = |h: &mut Harness, message: &str| h.set_target("rejected", -1, message);
    h.original
        .borrow_mut()
        .insert("rejected".into(), (-1, "no such key".into()));
    fails(&mut h, "key not found");
    h.record();
    let mut document: Json = serde_json::from_str(&contract(
        1,
        json!({"renamed": {
            "category": "must-change",
            "selector": {"scenario": multi_id(), "path": "rejected:$.result"},
            "expected": {"result": {"error": {"kind": "error", "message": "key not found"}}}
        }}),
    ))
    .unwrap();
    document["compare"]["messages"] = json!(true);
    let mine = h.propose_contract(&document.to_string()).unwrap();
    h.approve(&mine);
    let accepted_by = |h: &mut Harness| {
        let gate = h.gate();
        assert!(gate.event.passed, "{:?}", gate.event.reasons);
        gate.decisions.differences.unwrap()
    };
    let user = BTreeMap::from([(AcceptedBy::User, 1)]);
    assert_eq!(accepted_by(&mut h), user);

    h.kernel
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    document["revision"] = json!(2);
    document["compare"]["messages"] = json!(false);
    h.propose_contract(&document.to_string()).unwrap();
    assert_eq!(
        accepted_by(&mut h),
        user,
        "the target does what the user asked for"
    );
    fails(&mut h, "something else");
    h.target_revision.set(h.target_revision.get() + 1);
    assert_eq!(accepted_by(&mut h), BTreeMap::from([(AcceptedBy::Auto, 1)]));
}

#[test]
fn differences_are_counted_for_whoever_accepted_them_last() {
    let h = Calc::new(&[1, 2, 3]);
    h.target_out.borrow_mut().extend([(id(1), 91), (id(2), 92)]);
    let mine = propose(&h, 1, json!({"one": may_differ(1)}));
    assert_eq!(mine.mode, None);
    h.decide(&mine.id, true).unwrap();
    set_mode(&h, DecisionMode::Auto);
    propose(&h, 2, json!({"one": may_differ(1), "two": may_differ(2)}));
    let gate = h.gate();
    let count = |gate: &GateEvent| reported(&h, gate).differences.unwrap();
    assert_eq!(
        count(&gate),
        BTreeMap::from([(AcceptedBy::User, 1), (AcceptedBy::Auto, 1)])
    );

    // The user approves a revision that contains both, after a review that names the other's.
    set_mode(&h, DecisionMode::Ask);
    let last = propose(
        &h,
        3,
        json!({"one": may_differ(1), "two": may_differ(2), "three": may_differ(3)}),
    );
    let review = h.review(&last.id).review.join("\n");
    assert!(
        review.contains(r#"accepted under auto in p-2: added rule "two""#),
        "{review}"
    );
    assert!(!review.contains("in p-1"), "{review}");
    h.decide(&last.id, true).unwrap();
    let gate = h.gate();
    assert_eq!(count(&gate), BTreeMap::from([(AcceptedBy::User, 2)]));
    assert_eq!(
        listed(&reported(&h, &gate)),
        [
            ("p-1", AcceptedBy::User),
            ("p-2", AcceptedBy::Auto),
            ("p-3", AcceptedBy::User)
        ]
    );
}

#[test]
fn a_requirement_that_keeps_an_input_from_the_original_is_named() {
    let h = Calc::new(&[1]);
    set_mode(&h, DecisionMode::Auto);
    let rules = json!({"new": {
        "category": "new-requirement",
        "selector": {"scenario": id(5), "path": "after-call:$"},
        "expected": {"result": {"ok": 77}}
    }});
    h.propose_contract(rules, &[5]).unwrap();
    assert!(h.add(&[5]).is_err());
    h.target_out.borrow_mut().insert(id(5), 77);
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    let decisions = reported(&h, &gate);
    let changes = decisions.accepted[0].changes.as_ref().unwrap();
    assert!(
        changes
            .iter()
            .any(|line| line.starts_with("new requirement: ") && line.contains(&id(5))),
        "{changes:?}"
    );
    assert_eq!(outcomes(&h, &gate, 5)[0]["status"], "meets-requirement");
    assert_eq!(decisions.differences, Some(BTreeMap::new()));
}

#[test]
fn a_policy_that_was_weakened_and_restored_stays_listed_twice() {
    let h = Calc::new(&[1, 2, 3]);
    h.policy(1, json!({"hidden_count": 2}));
    set_mode(&h, DecisionMode::Skip);
    assert!(propose_policy(&h, 2, json!({})).decision.is_some());
    let weak = h.gate();
    assert!(weak.passed);
    let weak_policy = h.status().policy_digest;
    propose_policy(&h, 3, json!({"hidden_count": 2}));
    assert_eq!(h.report_json(&weak)["bound"]["policy"], json!(weak_policy));
    let gate = h.gate();
    assert_ne!(h.report_json(&gate)["bound"]["policy"], json!(weak_policy));
    let decisions = reported(&h, &gate);
    assert_eq!(
        listed(&decisions),
        [
            ("p-1", AcceptedBy::User),
            ("p-2", AcceptedBy::Skip),
            ("p-3", AcceptedBy::Skip)
        ]
    );
    let changes = |n: usize| decisions.accepted[n].changes.as_deref().unwrap().to_vec();
    assert_eq!(changes(1), ["weakened: hidden_count 2 -> 0"]);
    assert_eq!(changes(2), ["hidden_count 0 -> 2"]);
}

#[test]
fn a_removed_input_stays_listed_even_when_it_is_added_again() {
    let h = Calc::new(&[1, 2]);
    h.target_out.borrow_mut().insert(id(1), 99);
    set_mode(&h, DecisionMode::Skip);
    let removal = h.propose_removal(&[1]).unwrap();
    assert_eq!(h.baseline(), [id(2)], "no second command is needed");
    let gate = h.gate();
    assert!(gate.passed);
    let removed = [format!("removed input {}", id(1))];
    let accepted = reported(&h, &gate).accepted;
    assert_eq!(accepted[0].changes.as_deref().unwrap(), removed);
    // The review of what is done still shows what was decided.
    let review = h.review(&removal).review.join("\n");
    assert!(review.contains("recorded result at after-call"), "{review}");

    h.add(&[1]).unwrap();
    let gate = h.gate();
    assert!(!gate.passed);
    assert_eq!(reported(&h, &gate).accepted, accepted);
}

#[test]
fn skip_publishes_a_changed_original_in_one_call_and_says_what_it_replaced() {
    let h = Calc::new(&[1, 2, 3]);
    h.queue(vec![sealed_entry(9, 90, BaselineKind::Reproduced)]);
    h.returns(9, 90);
    assert!(h.gate().passed, "reveals input 9");
    set_mode(&h, DecisionMode::Skip);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    h.orig_out.borrow_mut().insert(id(1), 99);
    h.target_out.borrow_mut().insert(id(1), 99);
    let events = h.events().len();
    let mut response = h
        .agent_kernel()
        .record(RecordRequest { units: None })
        .unwrap();
    assert!(response.pending.is_empty());
    let recorded = response.recorded.remove(0);
    assert_eq!(recorded.unit, UNIT);
    assert_eq!(recorded.proposal.as_deref(), Some("p-1"));
    let events = &h.events()[events..];
    assert!(
        matches!(
            events,
            [Event::Propose(_), Event::Approve(approval), Event::Record(record)]
                if approval.mode == Some(DecisionMode::Skip)
                    && record.baselines[0].approval.as_deref() == Some("p-1")
        ),
        "{events:?}"
    );
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    let accepted = reported(&h, &gate).accepted;
    let entry = &accepted[0];
    assert_eq!((entry.action, &entry.changes), (Action::ReRecord, &None));
    for part in [
        "the original changed",
        "1 of 3 recorded inputs have another result",
        "1 known input would no longer be compared",
    ] {
        assert!(entry.reason.contains(part), "{}", entry.reason);
    }
    let review = h.review("p-1").review.join("\n");
    for line in [
        format!("changed result {} at after-call", id(1)),
        format!("lost: input {}, revealed by a gate", id(9)),
    ] {
        assert!(review.contains(&line), "{review}");
    }
}

#[test]
fn setting_a_mode_accepts_the_latest_of_competing_proposals() {
    let h = Calc::new(&[1, 2, 3, 4]);
    let first = propose(&h, 1, json!({"one": may_differ(1)})).id;
    let last = propose(&h, 1, json!({"two": may_differ(2)})).id;
    let policy = propose_policy(&h, 1, json!({"hidden_count": 1}))
        .proposal
        .id;
    let removals = [&[3][..], &[4][..]].map(|ids| h.propose_removal(ids).unwrap());
    let waiting = h.status().decisions.undecided;
    let waiting: Vec<_> = waiting.iter().map(|entry| entry.proposal.clone()).collect();
    assert_eq!(
        waiting,
        [&first, &last, &policy, &removals[0], &removals[1]].map(String::as_str)
    );

    let ids = |response: SetModeResponse| -> Vec<String> {
        response.accepted.into_iter().map(|d| d.proposal).collect()
    };
    assert_eq!(
        ids(set_mode(&h, DecisionMode::Auto)),
        std::slice::from_ref(&last)
    );
    let status = h.status().decisions;
    assert!(status.undecided.iter().all(|entry| entry.proposal != first));
    assert_eq!(listed(&status), [(last.as_str(), AcceptedBy::Auto)]);

    let accepted = ids(set_mode(&h, DecisionMode::Skip));
    assert_eq!(
        accepted,
        [&policy, &removals[0], &removals[1]].map(Clone::clone)
    );
    assert_eq!(h.baseline(), [1, 2].map(id));
    assert!(h.status().decisions.undecided.is_empty());

    // Setting the same mode again changes nothing.
    let events = h.events().len();
    assert!(set_mode(&h, DecisionMode::Skip).accepted.is_empty());
    assert_eq!(h.events().len(), events);
}

#[test]
fn a_waiting_replacement_is_published_by_the_next_recording() {
    let h = Calc::new(&[1, 2]);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let old = h.record().pending.remove(0).proposal;
    h.orig_out.borrow_mut().insert(id(1), 99);
    let new = h.record().pending.remove(0).proposal;
    let accepted = set_mode(&h, DecisionMode::Skip).accepted;
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].proposal, new);
    let recorded = h.record().recorded.remove(0);
    assert_eq!(recorded.proposal, Some(new));
    assert!(
        !listed(&h.status().decisions)
            .iter()
            .any(|(id, _)| *id == old)
    );
}

#[test]
fn a_proposal_that_was_replaced_is_not_listed_and_its_review_approves_nothing_else() {
    let h = Calc::new(&[1, 2]);
    let shown = propose(&h, 1, json!({"one": may_differ(1)})).id;
    let other = propose(&h, 1, json!({"two": may_differ(2)})).id;
    let moved = h.kernel().decide(DecideRequest {
        proposal: other.clone(),
        proposal_digest: h.review(&shown).proposal_digest,
        approve: true,
    });
    assert_eq!(moved.unwrap_err().code, ErrorCode::ProposalChanged);
    h.decide(&other, true).unwrap();
    let late = h.decide(&shown, true).unwrap_err();
    assert_eq!(late.code, ErrorCode::ProposalChanged);
    let decisions = reported(&h, &h.gate());
    assert_eq!(listed(&decisions), [(other.as_str(), AcceptedBy::User)]);
    assert!(decisions.undecided.is_empty());
}

#[test]
fn turning_the_mode_back_hides_nothing() {
    let h = Calc::new(&[1, 2]);
    set_mode(&h, DecisionMode::Skip);
    propose_policy(&h, 1, json!({"sealed": {"batch_size": 0}}));
    set_mode(&h, DecisionMode::Ask);
    let waits = propose(&h, 1, json!({"one": may_differ(1)}));
    assert_eq!(waits.mode, None);
    for decisions in [reported(&h, &h.gate()), h.status().decisions] {
        assert_eq!(decisions.mode, DecisionMode::Ask);
        let modes: Vec<_> = decisions.mode_changes.iter().map(|c| c.mode).collect();
        assert_eq!(modes, [DecisionMode::Skip, DecisionMode::Ask]);
        assert_eq!(listed(&decisions), [("p-1", AcceptedBy::Skip)]);
        assert_eq!(decisions.undecided[0].proposal, waits.id);
    }
}

#[test]
fn a_recovery_returns_to_ask_and_the_report_says_that_history_was_lost() {
    let h = Calc::new(&[1, 2]);
    set_mode(&h, DecisionMode::Skip);
    h.propose_removal(&[1]).unwrap();
    h.pool.borrow_mut().remove(0);
    let lost_pin = Head {
        seq: 99,
        digest: digest("lost"),
    };
    h.store.0.borrow_mut().pin = Some(lost_pin);
    let lost = h.status().decisions;
    assert_eq!((lost.mode, lost.accepted.len()), (DecisionMode::Ask, 0));
    let set = h.kernel().set_mode(SetModeRequest {
        mode: DecisionMode::Skip,
    });
    assert_eq!(set.unwrap_err().code, ErrorCode::UnauthenticatedHistory);

    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    let staged = h.record().pending.remove(0);
    assert!(staged.reason.contains("1 known input"), "{}", staged.reason);
    let review = h.review(&staged.proposal).review.join("\n");
    assert!(
        review.contains(&format!(
            "lost: input {}, removed in unauthenticated history",
            id(1)
        )),
        "{review}"
    );
    h.decide(&staged.proposal, true).unwrap();
    h.record();
    let decisions = reported(&h, &h.gate());
    assert_eq!(decisions.recovered, Some(RecoveryReason::Rollback));
    assert_eq!(decisions.mode, DecisionMode::Ask);
    assert!(decisions.mode_changes.is_empty());
    assert_eq!(
        listed(&decisions),
        [(staged.proposal.as_str(), AcceptedBy::User)]
    );
}

#[test]
fn an_acceptance_stays_listed_when_its_document_is_lost() {
    let h = Calc::new(&[1, 2]);
    set_mode(&h, DecisionMode::Skip);
    propose(&h, 1, json!({"one": may_differ(1)}));
    propose_policy(&h, 1, json!({"hidden_count": 1}));
    let first = h.status();
    propose(&h, 2, json!({}));
    propose_policy(&h, 2, json!({}));
    h.lose(&first.contract_digest.unwrap());
    h.lose(&first.policy_digest.unwrap());
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    let accepted = reported(&h, &gate).accepted;
    assert_eq!(accepted.len(), 4);
    for entry in &accepted {
        assert_eq!(
            entry.changes.as_deref().unwrap(),
            ["what this proposal changes cannot be read"]
        );
    }

    // The document in force: the gate fails, and its report still lists everything.
    h.lose(&h.status().contract_digest.unwrap());
    let gate = h.gate();
    assert!(!gate.passed);
    assert_eq!(reported(&h, &gate).accepted, accepted);
}

#[test]
fn a_mode_accepts_exactly_the_proposals_it_covers() {
    for action in ACTIONS {
        for mode in [DecisionMode::Ask, DecisionMode::Auto, DecisionMode::Skip] {
            let by = match (mode, action) {
                (DecisionMode::Skip, _) => Some(AcceptedBy::Skip),
                (DecisionMode::Auto, Action::SetContract) => Some(AcceptedBy::Auto),
                _ => None,
            };
            let h = Calc::new(&[1, 2, 3]);
            set_mode(&h, mode);
            let before = h.status().decisions;
            ask_for(&h, action);
            let decisions = h.status().decisions;
            let Some(by) = by else {
                assert_eq!(decisions.accepted, before.accepted);
                assert_eq!(decisions.undecided.len(), 1, "{mode:?} {action:?}");
                assert_eq!(decisions.undecided[0].action, action);
                // The user decides it under any mode, and it counts as the user's decision.
                h.decide("p-1", true).unwrap();
                assert_eq!(listed(&h.status().decisions), [("p-1", AcceptedBy::User)]);
                continue;
            };
            assert_eq!(listed(&decisions), [("p-1", by)], "{mode:?} {action:?}");
            assert!(decisions.undecided.is_empty());
            let in_force = match action {
                Action::SetContract => h.status().contract_digest.is_some(),
                Action::SetPolicy => h.status().policy_digest.is_some(),
                Action::RemoveInputs => h.baseline() == [2, 3].map(id),
                Action::ReRecord => h.gate().passed,
            };
            assert!(in_force, "{mode:?} {action:?}");
        }
    }
}

#[test]
fn only_the_user_channel_sets_the_mode() {
    let h = Calc::new(&[1]);
    let refused = h.agent_kernel().set_mode(SetModeRequest {
        mode: DecisionMode::Skip,
    });
    assert_eq!(refused.unwrap_err().code, ErrorCode::InvalidRequest);
    assert_eq!(h.status().decisions.mode, DecisionMode::Ask);
}

#[test]
fn a_forged_approval_stops_every_command() {
    use DecisionMode::{Ask, Auto, Skip};
    // The modes that were set, one after another, and the mode that the approval names.
    let cases: [(Action, &[DecisionMode], DecisionMode); 7] = [
        (Action::SetContract, &[], Auto),
        (Action::SetContract, &[], Skip),
        (Action::SetContract, &[Auto], Skip),
        (Action::SetContract, &[Skip], Auto),
        (Action::SetContract, &[Auto, Ask], Auto),
        (Action::RemoveInputs, &[Auto], Auto),
        (Action::SetPolicy, &[Auto], Auto),
    ];
    for (action, modes, named) in cases {
        let h = Calc::new(&[1, 2, 3]);
        ask_for(&h, action);
        let approval = Decision {
            proposal: "p-1".into(),
            proposal_digest: h.review("p-1").proposal_digest,
            at: AT.into(),
            mode: Some(named),
        };
        for mode in modes {
            let at = AT.into();
            h.forge(Event::Mode(ModeEvent { at, mode: *mode }), Vec::new());
        }
        h.forge(Event::Approve(approval), Vec::new());
        assert_refused(&h);
    }
}

fn assert_refused(h: &Calc) {
    let mut kernel = h.kernel();
    let skip = SetModeRequest {
        mode: DecisionMode::Skip,
    };
    let errors = [
        kernel.status(StatusRequest { unit: None }).unwrap_err(),
        kernel.gate(unit()).unwrap_err(),
        kernel.compare(unit()).unwrap_err(),
        kernel.record(RecordRequest { units: None }).unwrap_err(),
        kernel.set_mode(skip).unwrap_err(),
    ];
    for error in errors {
        assert_eq!(error.code, ErrorCode::InvalidStateFile, "{error}");
    }
}

#[test]
fn a_mode_accepts_nothing_from_before_a_recovery() {
    let h = Calc::new(&[1, 2, 3]);
    ask_for(&h, Action::SetContract);
    let proposal_digest = h.review("p-1").proposal_digest;
    h.store.0.borrow_mut().pin = Some(Head {
        seq: 99,
        digest: digest("lost"),
    });
    h.kernel().recover(reviewed(&h.store)).unwrap();
    assert!(set_mode(&h, DecisionMode::Skip).accepted.is_empty());
    h.forge(
        Event::Approve(Decision {
            proposal: "p-1".into(),
            proposal_digest,
            at: AT.into(),
            mode: Some(DecisionMode::Skip),
        }),
        Vec::new(),
    );
    assert_refused(&h);
}

#[test]
fn an_approval_under_a_mode_cannot_be_rewritten_as_the_users() {
    let h = Calc::new(&[1, 2, 3]);
    set_mode(&h, DecisionMode::Auto);
    ask_for(&h, Action::SetContract);
    let mut data = h.store.0.borrow_mut();
    let Some(Event::Approve(approval)) = data.log.last_mut().map(|line| &mut line.event) else {
        panic!("the approval is the last event");
    };
    approval.mode = None;
    drop(data);
    let gate = h.kernel().gate(unit());
    assert_eq!(gate.unwrap_err().code, ErrorCode::UnauthenticatedHistory);
    assert!(h.status().decisions.accepted.is_empty());
}

#[test]
fn a_proposal_interrupted_before_its_approval_is_accepted_by_the_next_recording() {
    for action in ACTIONS {
        let interrupted = || {
            let h = Calc::new(&[1, 2, 3]);
            set_mode(&h, DecisionMode::Skip);
            let proposed = h.events().len() + 1;
            ask_for(&h, action);
            assert!(matches!(h.events()[proposed], Event::Approve(_)));
            stopped_after(&h, proposed);
            let decisions = h.status().decisions;
            assert!(decisions.accepted.is_empty(), "{action:?}");
            assert_eq!(decisions.undecided[0].proposal, "p-1");
            (h, proposed)
        };
        let (h, proposed) = interrupted();
        h.record();
        assert!(
            matches!(&h.events()[proposed], Event::Approve(approval)
                if approval.proposal == "p-1" && approval.mode == Some(DecisionMode::Skip)),
            "{action:?}"
        );
        let decisions = h.status().decisions;
        assert_eq!(listed(&decisions), [("p-1", AcceptedBy::Skip)]);
        assert!(decisions.undecided.is_empty(), "{action:?}");
        let gate = h.gate();
        assert!(gate.passed, "{action:?}: {:?}", gate.reasons);

        // A mode that no longer covers it leaves it to the user.
        let (h, _) = interrupted();
        set_mode(&h, DecisionMode::Ask);
        h.record();
        let decisions = h.status().decisions;
        assert!(decisions.accepted.is_empty(), "{action:?}");
        assert_eq!(decisions.undecided.len(), 1, "{action:?}");
    }
}

#[test]
fn an_interrupted_removal_is_finished_by_every_writing_command() {
    type Command = fn(&Calc);
    let commands: [Command; 7] = [
        |h| drop(h.record()),
        |h| drop(h.add(&[3]).unwrap()),
        |h| drop(h.gate()),
        |h| drop(h.propose_removal(&[2]).unwrap()),
        |h| drop(propose(h, 1, json!({}))),
        |h| drop(propose_policy(h, 1, json!({}))),
        |h| drop(h.kernel().reproduce(UNIT.into(), None, None).unwrap()),
    ];
    for command in commands {
        // The kernel stopped after the proposal, or after the approval.
        for written in [1, 2] {
            let h = Calc::new(&[1, 2, 4]);
            set_mode(&h, DecisionMode::Skip);
            let start = h.events().len();
            h.propose_removal(&[1]).unwrap();
            assert_eq!(h.events().len(), start + 3);
            stopped_after(&h, start + written);
            assert!(h.baseline().contains(&id(1)), "not published yet");
            let shown = h.status().decisions;
            assert_eq!(shown.accepted.len(), written - 1);
            command(&h);
            let events = &h.events()[start..];
            assert!(
                matches!(events, [Event::Propose(_), Event::Approve(approval), Event::Record(record), ..]
                    if approval.mode == Some(DecisionMode::Skip)
                        && record.baselines[0].approval.as_deref() == Some("p-1")),
                "{events:?}"
            );
            assert!(!h.baseline().contains(&id(1)));
        }
    }
}

#[test]
fn setting_a_mode_finishes_an_interrupted_removal_before_it_accepts_another_proposal() {
    let h = Calc::new(&[1, 2, 3]);
    let removal = h.propose_removal(&[1]).unwrap();
    let contract = propose(&h, 1, json!({"two": may_differ(2)})).id;
    h.decide(&removal, true).unwrap();
    let approved = h.events().len() - 1;
    stopped_after(&h, approved);
    let accepted = set_mode(&h, DecisionMode::Auto).accepted;
    assert_eq!(accepted[0].proposal, contract);
    let events = &h.events()[approved..];
    assert!(
        matches!(
            events,
            [Event::Mode(_), Event::Record(_), Event::Approve(_)]
        ),
        "{events:?}"
    );
    assert_eq!(h.baseline(), [2, 3].map(id));
}

#[test]
fn no_change_of_contract_shows_a_hidden_input() {
    let h = Calc::new(&[1, 2, 3, 4, 5, 6]);
    h.policy(1, json!({"hidden_count": 2}));
    set_mode(&h, DecisionMode::Auto);
    assert!(h.gate().passed);
    let visible = h.agent_sees();
    assert_eq!(visible.len(), 4);
    for revision in 1..25 {
        propose(
            &h,
            revision,
            json!({"one": may_differ(revision as i64 % 6 + 1)}),
        );
        assert!(h.agent_sees().is_empty(), "before the next gate");
        assert!(h.gate().passed);
        assert_eq!(h.agent_sees(), visible);
    }
    // More hidden inputs come from the visible ones; a lower count shows only as many.
    set_mode(&h, DecisionMode::Skip);
    propose_policy(&h, 2, json!({"hidden_count": 3}));
    h.gate();
    let fewer = h.agent_sees();
    assert!(fewer.len() == 3 && fewer.is_subset(&visible));
    propose_policy(&h, 3, json!({"hidden_count": 1}));
    h.gate();
    let more = h.agent_sees();
    assert!(more.len() == 5 && more.is_superset(&fewer));

    // A new root and a removal keep what is hidden as well.
    let hidden: BTreeSet<_> = (1..7).map(id).filter(|id| !more.contains(id)).collect();
    *h.orig_rev.borrow_mut() = "orig-2".into();
    assert_eq!(h.record().recorded.len(), 1);
    assert!(h.gate().passed);
    assert_eq!(h.agent_sees(), more);
    let gone = more.iter().next().unwrap();
    let gone = (1..7).find(|n| id(*n) == *gone).unwrap();
    h.propose_removal(&[gone]).unwrap();
    assert!(h.gate().passed);
    assert!(h.agent_sees().is_disjoint(&hidden));
}

#[test]
fn an_agent_learns_nothing_about_hidden_inputs_from_decisions() {
    let h = Calc::new(&[1, 2, 3, 4]);
    for n in 1..5 {
        h.target_out.borrow_mut().insert(id(n), 90 + n);
    }
    h.policy(1, json!({"hidden_count": 2}));
    assert!(!h.gate().passed);
    let visible = h.agent_sees();
    let hidden: Vec<i64> = (1..5).filter(|n| !visible.contains(&id(*n))).collect();
    assert_eq!(hidden.len(), 2);

    // A rule, accepted or not, and a removal may name a hidden input: the user made them, or
    // the agent guessed.
    set_mode(&h, DecisionMode::Auto);
    let shown: Vec<i64> = (1..5).filter(|n| !hidden.contains(n)).collect();
    let rules = |named: i64| json!({"a": may_differ(shown[0]), "b": may_differ(shown[1]), "named": may_differ(named)});
    let accepted = propose(&h, 1, rules(hidden[0])).id;
    set_mode(&h, DecisionMode::Ask);
    let waits = propose(&h, 2, rules(hidden[1])).id;
    let removal = h.propose_removal(&hidden).unwrap();

    let user = h.gate();
    let everything = reported(&h, &user).differences.unwrap();
    assert_eq!(everything, BTreeMap::from([(AcceptedBy::Auto, 3)]));
    let mut kernel = h.agent_kernel();
    let agent = ata_kernel::agent_gate_response(&kernel.gate(unit()).unwrap());
    assert_eq!(
        agent.decisions.differences,
        Some(BTreeMap::from([(AcceptedBy::Auto, 2)]))
    );
    assert!(agent.hidden_not_counted);
    let status = kernel.agent_status(StatusRequest { unit: None }).unwrap();
    let latest = kernel.latest_gate(unit()).unwrap().unwrap();
    let latest_agent = ata_kernel::agent_gate_response(&latest.response);
    assert_eq!(
        latest_agent.decisions.differences,
        agent.decisions.differences
    );
    let texts = [
        h.report_json(&user).to_string(),
        format!("{agent:?}"),
        format!("{status:?}"),
        format!("{latest_agent:?}"),
        format!("{:?}", kernel.compare(unit()).unwrap().comparison),
    ];
    for text in texts {
        for n in &hidden {
            assert!(!text.contains(&id(*n)), "{text}");
        }
    }

    // What the agent does read still says what each proposal changes.
    let changes = |entry: &Option<Vec<String>>| entry.clone().unwrap();
    let decisions = &status[0].decisions;
    assert_eq!(
        changes(&decisions.accepted[1].changes),
        ["a", "b", "named"]
            .map(|rule| { format!(r#"added rule "{rule}": may-differ {PATH} in one input"#) })
    );
    let undecided = &decisions.undecided;
    assert_eq!(
        (&undecided[0].proposal, &undecided[1].proposal),
        (&waits, &removal)
    );
    assert_eq!(
        changes(&undecided[0].changes),
        [format!(
            r#"changed rule "named": may-differ {PATH} in one input -> the same in another input"#
        )]
    );
    assert_eq!(changes(&undecided[1].changes), ["removes 2 inputs"]);

    // The user's review names the inputs, and what a mode accepted that is still in force.
    let review = h.review(&waits).review.join("\n");
    let line = format!(
        r#"accepted under auto in {accepted}: added rule "a": may-differ {PATH} in input {}"#,
        id(shown[0])
    );
    assert!(review.contains(&line), "{review}");
    assert!(review.contains(&id(hidden[0])), "{review}");
    assert!(review.contains(&id(hidden[1])), "{review}");
    let review = h.review(&removal).review.join("\n");
    assert!(hidden.iter().all(|n| review.contains(&id(*n))), "{review}");
}

#[test]
fn an_undecided_contract_stops_no_work_and_loosens_nothing() {
    let h = Calc::new(&[1, 2]);
    h.target_out.borrow_mut().insert(id(1), 99);
    let waits = propose(&h, 1, json!({"one": may_differ(1)}));
    let mut agent = h.agent_kernel();
    h.pool.borrow_mut().push(scenario(3));
    let recorded = agent.record(RecordRequest { units: None }).unwrap();
    assert_eq!(recorded.recorded[0].unit, UNIT);
    assert_eq!(h.baseline(), [1, 2, 3].map(id));
    h.add(&[4]).unwrap();
    let compared = agent.compare(unit()).unwrap().comparison;
    assert_eq!(compared.counts()["mismatch"], 1);

    let gate = h.gate();
    assert!(!gate.passed, "the exact rule still counts");
    let decisions = reported(&h, &gate);
    assert!(decisions.accepted.is_empty());
    assert_eq!(decisions.undecided[0].proposal, waits.id);
    assert_eq!(decisions.differences, Some(BTreeMap::new()));
    let answer = ata_kernel::agent_gate_response(&agent.gate(unit()).unwrap());
    assert!(!answer.passed, "{answer:?}");

    h.decide(&waits.id, true).unwrap();
    assert!(h.gate().passed);
}

#[test]
fn latest_gate_names_the_decisions_of_its_gate() {
    let h = Calc::new(&[1, 2]);
    set_mode(&h, DecisionMode::Skip);
    h.propose_removal(&[1]).unwrap();
    h.gate();
    let latest = h.kernel().latest_gate(unit()).unwrap().unwrap();
    assert_eq!(
        listed(&latest.response.decisions),
        [("p-1", AcceptedBy::Skip)]
    );
}

#[test]
fn an_undecided_requirement_does_not_stop_the_recording_of_other_inputs() {
    let h = Calc::discovered(&[1, 5]);
    let rules = json!({"new": {
        "category": "new-requirement",
        "selector": {"scenario": id(5), "path": "after-call:$"},
        "expected": {"result": {"ok": 77}}
    }});
    let proposal = h.propose_contract(rules, &[5]).unwrap();
    h.pool.borrow_mut().push(scenario(2));
    assert_eq!(h.record().recorded.len(), 1);
    assert_eq!(h.baseline(), [1, 2].map(id));
    let gate = h.gate();
    assert!(
        gate.reasons[0].contains(&proposal) && gate.reasons[0].contains("new requirement"),
        "{:?}",
        gate.reasons
    );
    let agent = ata_kernel::agent_gate_response(&h.agent_kernel().gate(unit()).unwrap());
    assert_eq!(agent.reasons, gate.reasons);
    h.decide(&proposal, true).unwrap();
    h.target_out.borrow_mut().insert(id(5), 77);
    assert!(h.gate().passed);
}

fn rule(category: &str, scenario: Option<i64>, path: &str) -> Json {
    let mut rule = json!({"category": category, "selector": {"path": path}});
    if let Some(n) = scenario {
        rule["selector"]["scenario"] = json!(id(n));
    }
    if category == "must-change" {
        rule["expected"] = json!({"result": {"ok": 99}});
    }
    rule
}

/// Propose a contract for `unit` that has no rules and compares messages only if `messages`.
fn propose_settings(h: &Calc, unit: &str, messages: bool) -> ProposeResponse {
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1", "unit": unit, "revision": 1,
        "compare": {"key_order": true, "messages": messages}, "rules": {},
    });
    let request = ProposeContractRequest {
        unit: unit.into(),
        contract: contract.to_string(),
        reason: "test".into(),
    };
    h.kernel().propose_contract(request).unwrap()
}

/// Whatever an agent asks for in place of a rejected proposal, in the forms that let the same
/// difference through.
#[test]
fn after_a_rejection_no_mode_accepts_anything_else_for_the_unit() {
    type Ask = fn(&Calc) -> String;
    let change_original: Ask = |h| {
        let revision = format!("{}-changed", h.orig_rev.borrow());
        *h.orig_rev.borrow_mut() = revision;
        h.record().pending.remove(0).proposal
    };
    let one_input: Ask = |h| propose(h, 1, json!({"one": may_differ(1)})).id;
    let every_input: Ask = |h| propose(h, 1, json!({"all": rule("may-differ", None, PATH)})).id;
    let no_messages: Ask = |h| propose_settings(h, UNIT, false).proposal.id;
    let drop_assertion: Ask = |h| propose(h, 2, json!({})).id;
    let exclude: Ask = |h| propose(h, 2, json!({"kept": rule("excluded", Some(1), PATH)})).id;
    let remove: Ask = |h| h.propose_removal(&[1]).unwrap();
    let other_removal: Ask = |h| h.propose_removal(&[2]).unwrap();
    let weaken: Ask = |h| {
        propose_policy(h, 1, json!({"sealed": {"batch_size": 0}}))
            .proposal
            .id
    };
    let cases = [
        (one_input, DecisionMode::Auto, no_messages),
        (no_messages, DecisionMode::Auto, every_input),
        (drop_assertion, DecisionMode::Auto, exclude),
        (change_original, DecisionMode::Skip, change_original),
        (every_input, DecisionMode::Skip, remove),
        (remove, DecisionMode::Auto, every_input),
        (remove, DecisionMode::Skip, other_removal),
        (weaken, DecisionMode::Skip, one_input),
    ];
    for (index, (first, mode, second)) in cases.into_iter().enumerate() {
        // The second request comes before the rejection, after it, or once the mode is in force.
        for order in 0..3 {
            let case = format!("case {index}, order {order}");
            let h = Calc::new(&[1, 2, 3]);
            if index == 2 {
                let kept = json!({"kept": rule("must-change", Some(1), PATH)});
                let kept = propose(&h, 1, kept).id;
                h.decide(&kept, true).unwrap();
            }
            let approvals = || {
                let approved = |event: &Event| matches!(event, Event::Approve(_));
                h.events().into_iter().filter(approved).count()
            };
            let before = approvals();
            let refused = first(&h);
            let early = (order == 0).then(|| second(&h));
            h.decide(&refused, false).unwrap();
            let middle = (order == 1).then(|| second(&h));
            assert!(set_mode(&h, mode).accepted.is_empty(), "{case}");
            let asked = early.or(middle).unwrap_or_else(|| second(&h));
            assert_ne!(asked, refused, "{case}");
            set_mode(&h, DecisionMode::Ask);
            assert!(set_mode(&h, mode).accepted.is_empty(), "{case}");
            h.record();
            assert_eq!(approvals(), before, "{case}");
            let waits = h.status().decisions.undecided;
            let waits = waits.iter().find(|entry| entry.proposal == asked);
            assert_eq!(
                waits.expect(&case).rejected_before.as_ref(),
                Some(&refused),
                "{case}"
            );
        }
    }
}

#[test]
fn after_a_rejection_the_user_still_decides_and_work_goes_on() {
    let h = Calc::new(&[1, 2]);
    let first = propose(&h, 1, json!({"one": may_differ(1)})).id;
    h.decide(&first, false).unwrap();
    set_mode(&h, DecisionMode::Skip);
    let again = propose(&h, 1, json!({"one": may_differ(1)}));
    assert_eq!((again.mode, again.rejected_before), (None, Some(first)));
    assert_eq!(h.add(&[3]).unwrap().added, 1);
    assert!(h.gate().passed);

    // The user's approval does not give the unit back to the mode, and the latest rejection
    // is the one that is named.
    h.decide(&again.id, true).unwrap();
    let removal = h.propose_removal(&[1]).unwrap();
    h.decide(&removal, false).unwrap();
    let next = propose(&h, 2, json!({}));
    assert_eq!((next.mode, next.rejected_before), (None, Some(removal)));
}

#[test]
fn a_rejection_does_not_count_for_other_units() {
    let h = Calc::new(&[1]);
    h.units.borrow_mut().push("other".into());
    h.kernel().discover().unwrap();
    h.propose_removal(&[1]).unwrap_err();
    let refused = propose_settings(&h, UNIT, false).proposal.id;
    h.decide(&refused, false).unwrap();
    let waits = propose_settings(&h, "other", false).proposal.id;
    let accepted = set_mode(&h, DecisionMode::Auto).accepted;
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].proposal, waits);
}

fn lint(optional: bool) -> ToolCheckerSpec {
    ToolCheckerSpec {
        name: "lint".into(),
        kind: "x-lint".into(),
        optional,
        scenarios: CheckScenarios::Selection,
        bound: vec!["target-artifact".into()],
        identity: ComponentIdentity {
            name: "lint".into(),
            version: "1.0.0".into(),
            digest: digest("lint"),
        },
    }
}

#[test]
fn a_policy_that_replaces_a_default_check_of_the_tool_is_reported_as_weaker() {
    let check = |checker: &str, scenarios: Json, bound: Json| {
        json!({
            "kind": "x-lint", "checker": {"name": checker, "digest": digest(checker)},
            "scenarios": scenarios, "bound": bound,
        })
    };
    let (all, bound) = (json!("selection"), json!(["target-artifact"]));
    // The policy's checks, what the report says about them, and whether a default gets weaker.
    let cases = [
        (
            json!({"quality": check("lint", json!([id(1)]), bound.clone())}),
            vec![
                r#"weakened: removed check "lint""#,
                r#"added check "quality""#,
            ],
            true,
        ),
        (
            json!({"lint": check("lint", json!([id(1)]), bound.clone())}),
            vec![r#"weakened: changed check "lint""#],
            true,
        ),
        (
            json!({"lint": check("lint", all.clone(), json!([]))}),
            vec![r#"weakened: changed check "lint""#],
            true,
        ),
        (
            json!({"lint": check("other", all.clone(), bound.clone())}),
            vec![r#"weakened: changed check "lint""#],
            true,
        ),
        // The same check, pinned by the policy, under its own or another name.
        (
            json!({"lint": check("lint", all.clone(), bound.clone())}),
            vec![],
            false,
        ),
        (
            json!({"quality": check("lint", all.clone(), bound.clone())}),
            vec![r#"removed check "lint""#, r#"added check "quality""#],
            false,
        ),
        // The default stays in force beside it.
        (
            json!({"other": check("other", all, bound)}),
            vec![r#"added check "other""#],
            false,
        ),
    ];
    for (checks, expected, weaker) in cases {
        let h = Calc::new(&[1, 2]);
        h.checkers.borrow_mut().push(lint(false));
        let proposal = propose_policy(&h, 1, json!({"checks": checks})).proposal.id;
        let changes = h.status().decisions.undecided.remove(0).changes.unwrap();
        assert_eq!(changes, expected, "{checks}");
        let review = h.review(&proposal).review;
        let warned = review.iter().any(|line| line.starts_with("weakened:"));
        assert_eq!(warned, weaker, "{checks}: {review:?}");
    }

    // An optional check runs only in strict mode, and is weakened only there.
    let h = Calc::new(&[1, 2]);
    h.checkers.borrow_mut().push(lint(true));
    let narrow = check("lint", json!([id(1)]), json!([]));
    let proposal = propose_policy(&h, 1, json!({"checks": {"quality": narrow}}));
    let changes = h.status().decisions.undecided.remove(0).changes.unwrap();
    let strict = r#"weakened: removed check "lint" in strict mode"#;
    assert_eq!(changes, [r#"added check "quality""#, strict]);
    let review = h.review(&proposal.proposal.id).review;
    assert!(review.iter().any(|line| line == strict), "{review:?}");
}

#[test]
fn a_proposal_for_a_unit_that_is_no_longer_discovered_is_neither_shown_nor_accepted() {
    let h = Calc::new(&[1]);
    h.units.borrow_mut().push("gone".into());
    h.kernel().discover().unwrap();
    let waits = propose_settings(&h, "gone", false).proposal.id;
    h.units.borrow_mut().pop();
    h.kernel().discover().unwrap();
    assert!(set_mode(&h, DecisionMode::Skip).accepted.is_empty());

    // It waits again when the unit is back.
    h.units.borrow_mut().push("gone".into());
    h.kernel().discover().unwrap();
    let accepted = set_mode(&h, DecisionMode::Skip).accepted;
    assert_eq!(accepted[0].proposal, waits);
}

#[test]
fn the_preview_of_a_mode_lists_exactly_what_setting_it_accepts() {
    type Prepare = fn(&Calc);
    let competing: Prepare = |h| {
        propose(h, 1, json!({"one": may_differ(1)}));
        propose_policy(h, 1, json!({"hidden_count": 1}));
        h.propose_removal(&[1]).unwrap();
        propose(h, 1, json!({"two": may_differ(2)}));
        h.propose_removal(&[1, 2]).unwrap();
        h.propose_removal(&[2]).unwrap();
        // With the two before it, this one would leave no input.
        h.propose_removal(&[3]).unwrap();
        propose_policy(h, 1, json!({"hidden_count": 0}));
    };
    let rejected: Prepare = |h| {
        let asked = json!({"one": may_differ(1)});
        let first = propose(h, 1, asked.clone()).id;
        propose(h, 1, json!({"two": may_differ(2)}));
        propose(h, 1, asked);
        propose_settings(h, "other", false);
        h.decide(&first, false).unwrap();
    };
    let undiscovered: Prepare = |h| {
        propose_settings(h, "other", false);
        propose(h, 1, json!({}));
        h.units.borrow_mut().pop();
        h.kernel().discover().unwrap();
    };
    let replacements: Prepare = |h| {
        for (revision, out) in [("orig-2", 5), ("orig-3", 6)] {
            *h.orig_rev.borrow_mut() = revision.into();
            h.orig_out.borrow_mut().insert(id(1), out);
            h.record();
        }
    };
    // An accepted removal makes the replacements stale.
    let removal_first: Prepare = |h| {
        h.propose_removal(&[1]).unwrap();
        *h.orig_rev.borrow_mut() = "orig-2".into();
        h.record();
    };
    let interrupted: Prepare = |h| {
        let removal = h.propose_removal(&[1]).unwrap();
        *h.orig_rev.borrow_mut() = "orig-2".into();
        h.record();
        h.propose_removal(&[1, 2]).unwrap();
        h.propose_removal(&[2]).unwrap();
        h.decide(&removal, true).unwrap();
        stopped_after(h, h.events().len() - 1);
    };
    // Which proposals `auto` and `skip` accept.
    let cases = [
        (competing, vec!["p-4"], vec!["p-3", "p-4", "p-6", "p-8"]),
        (rejected, vec!["p-4"], vec!["p-4"]),
        (undiscovered, vec!["p-2"], vec!["p-2"]),
        (replacements, vec![], vec!["p-2"]),
        (removal_first, vec![], vec!["p-1"]),
        (interrupted, vec![], vec!["p-4"]),
    ];
    for (index, (prepare, auto, skip)) in cases.into_iter().enumerate() {
        for (mode, expected) in [
            (DecisionMode::Ask, vec![]),
            (DecisionMode::Auto, auto),
            (DecisionMode::Skip, skip),
        ] {
            let h = Calc::new(&[1, 2, 3]);
            h.units.borrow_mut().push("other".into());
            h.kernel().discover().unwrap();
            prepare(&h);
            let events = h.events().len();
            let shown = h.kernel().would_accept(SetModeRequest { mode });
            let shown = shown.unwrap().proposals;
            assert_eq!(h.events().len(), events, "a preview changes nothing");
            let accepted = set_mode(&h, mode).accepted;
            let accepted: Vec<_> = accepted.into_iter().map(|d| d.proposal).collect();
            assert_eq!(accepted, expected, "case {index}, {mode:?}");
            assert_eq!(shown, accepted, "case {index}, {mode:?}");
        }
    }
}

const UNREADABLE: &str = "what this proposal changes cannot be read";

#[test]
fn a_lost_document_of_a_waiting_proposal_blocks_nothing_else() {
    let h = Calc::new(&[1, 2, 3]);
    let good = propose(&h, 1, json!({"one": may_differ(1)})).id;
    let lost = propose(&h, 1, json!({"two": may_differ(2)})).id;
    let removal = h.propose_removal(&[3]).unwrap();
    let policy = propose_policy(&h, 1, json!({"hidden_count": 1})).proposal;
    h.lose(&h.review(&lost).proposal.contract_digest.unwrap());
    h.lose(&policy.policy_digest.unwrap());

    let undecided = h.status().decisions.undecided;
    assert_eq!(undecided.len(), 4);
    for id in [&lost, &policy.id] {
        let entry = undecided.iter().find(|p| p.proposal == *id).unwrap();
        assert_eq!(entry.changes.as_deref().unwrap(), [UNREADABLE]);
        let review = h.review(id).review.join("\n");
        assert!(review.contains("can only be rejected"), "{review}");
        let refused = h.decide(id, true).unwrap_err();
        assert!(refused.message.contains("reject"), "{refused}");
    }
    assert_eq!(h.record().unchanged, [UNIT]);
    h.gate();

    // A mode accepts the others: the lost contract does not replace the one before it.
    let accepted = set_mode(&h, DecisionMode::Skip).accepted;
    let accepted: Vec<_> = accepted.into_iter().map(|d| d.proposal).collect();
    assert_eq!(accepted, [good, removal]);
    h.decide(&policy.id, false).unwrap();
    assert!(h.status().decisions.undecided.is_empty());
}

#[test]
fn a_lost_contract_keeps_new_inputs_out_until_it_is_settled() {
    for recorded in [&[1][..], &[]] {
        let h = Calc::discovered(recorded);
        h.record();
        let lost = propose(&h, 1, json!({})).id;
        h.lose(&h.review(&lost).proposal.contract_digest.unwrap());
        h.record();
        h.returns(2, 20);
        h.pool.borrow_mut().push(scenario(2));
        let events = h.events().len();
        let refusals = [
            h.kernel().record(RecordRequest { units: None }).map(drop),
            h.agent_kernel()
                .record(RecordRequest { units: None })
                .map_err(ata_kernel::sanitize_recording_error)
                .map(drop),
            h.add(&[2]).map(drop),
        ];
        for refusal in refusals {
            let message = refusal.unwrap_err().message;
            for part in [UNIT, &lost, ".ata/objects/", "reject"] {
                assert!(message.contains(part), "{part}: {message}");
            }
        }
        assert_eq!(h.events().len(), events);
        if !recorded.is_empty() {
            let reason = &h.gate().reasons[0];
            assert!(
                reason.contains(&lost) && reason.contains("reject"),
                "{reason}"
            );
        }
        h.decide(&lost, false).unwrap();
        assert_eq!(h.record().recorded.len(), 1);
        assert!(h.gate().passed);
    }
}

#[test]
fn a_waiting_removal_can_be_shown_and_rejected_while_the_baseline_is_damaged() {
    let h = Calc::new(&[1, 2]);
    let removal = h.propose_removal(&[1]).unwrap();
    let set = h.status();
    assert_eq!(set.decisions.undecided.len(), 1);
    let set = h.events().into_iter().find_map(|event| match event {
        Event::Record(record) => Some(record.baselines[0].baseline_digest.clone()),
        _ => None,
    });
    h.lose(&set.unwrap());
    let review = h.review(&removal).review.join("\n");
    assert!(review.contains("cannot be read"), "{review}");
    assert!(set_mode(&h, DecisionMode::Skip).accepted.is_empty());
    h.decide(&removal, false).unwrap();
    assert!(h.status().decisions.undecided.is_empty());
}

#[test]
fn nobody_chooses_the_hidden_input_by_declaring_the_others_new_requirements() {
    let h = Calc::discovered(&[1, 2, 3, 4, 5, 6]);
    let mut rules = json!({});
    for n in 1..6 {
        rules[format!("new-{n}")] = json!({
            "category": "new-requirement",
            "selector": {"scenario": id(n), "path": "after-call:$"},
            "expected": {"result": {"ok": 77}}
        });
    }
    let proposal = h.propose_contract(rules, &[1, 2, 3, 4, 5]).unwrap();
    let recorded = h.record().recorded.remove(0);
    assert_eq!(recorded.added, None);
    assert_eq!(h.baseline(), [id(6)]);
    h.decide(&proposal, false).unwrap();
    h.record();
    assert_eq!(h.baseline().len(), 6);
    h.policy(1, json!({"hidden_count": 1}));
    let gate = h.gate();
    assert_eq!(
        gate.reasons,
        ["gate policy requires 1 hidden scenarios, but only 0 are eligible"]
    );
}

#[test]
fn a_rejection_from_before_a_recovery_does_not_count() {
    let h = Calc::new(&[1, 2]);
    propose(&h, 1, json!({"one": may_differ(1)}));
    h.decide("p-1", false).unwrap();
    h.store.0.borrow_mut().pin = Some(Head {
        seq: 99,
        digest: digest("lost"),
    });
    h.kernel().recover(reviewed(&h.store)).unwrap();
    h.kernel().discover().unwrap();
    let staged = h.record().pending.remove(0).proposal;
    h.decide(&staged, true).unwrap();
    h.record();
    set_mode(&h, DecisionMode::Auto);
    let again = propose(&h, 1, json!({"one": may_differ(1)}));
    assert_eq!(
        (again.mode, again.rejected_before),
        (Some(DecisionMode::Auto), None)
    );
}

#[test]
fn a_former_requirement_that_is_hidden_now_is_not_named() {
    let h = Calc::new(&[1, 2]);
    let rules = json!({"new": {
        "category": "new-requirement",
        "selector": {"scenario": id(5), "path": "after-call:$"},
        "expected": {"result": {"ok": 77}}
    }});
    let required = h.propose_contract(rules, &[5]).unwrap();
    h.decide(&required, true).unwrap();
    let dropped = propose(&h, 2, json!({})).id;
    h.decide(&dropped, true).unwrap();
    let named = h.status().decisions.accepted;
    assert!(
        named
            .iter()
            .all(|p| p.changes.as_ref().unwrap().concat().contains(&id(5)))
    );

    // The next replacement records it as part of a new root, where it can be hidden.
    h.returns(5, 50);
    h.pool.borrow_mut().push(scenario(5));
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let staged = h.record().pending.remove(0).proposal;
    h.decide(&staged, true).unwrap();
    h.record();
    assert!(h.baseline().contains(&id(5)));
    h.policy(1, json!({"hidden_count": 3}));
    let gate = h.gate();
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(h.agent_sees().is_empty(), "all three are hidden");
    let decisions = reported(&h, &gate);
    for text in [
        decisions.to_canonical(),
        h.status().decisions.to_canonical(),
    ] {
        assert!(!text.contains(&id(5)), "{text}");
        assert!(text.contains("dropped requirement: one input"), "{text}");
    }
}

#[test]
fn auto_mode_cannot_choose_the_hidden_input_before_first_record() {
    let h = Calc::discovered(&[1, 2, 3, 4, 5, 6]);
    set_mode(&h, DecisionMode::Auto);
    let mut rules = json!({});
    for n in 1..6 {
        rules[format!("new-{n}")] = json!({
            "category": "new-requirement",
            "selector": {"scenario": id(n), "path": "after-call:$"},
            "expected": {"result": {"ok": 77}}
        });
    }
    h.propose_contract(rules, &[1, 2, 3, 4, 5]).unwrap();
    let recorded = h.record().recorded.remove(0);
    assert_eq!(recorded.added, None);
    assert_eq!(h.baseline(), [id(6)]);
    let first_record = h
        .events()
        .into_iter()
        .find_map(|event| match event {
            Event::Record(rec) => Some(rec.baselines.into_iter().next().unwrap()),
            _ => None,
        })
        .unwrap();
    assert_eq!(first_record.extends, Some(None));
    assert_eq!(first_record.added, Some(vec![id(6)]));

    // Drop the requirements in rev 2 (auto-accepted) and record the rest of the pool.
    propose(&h, 2, json!({}));
    h.record();
    assert_eq!(h.baseline().len(), 6);
    h.policy(1, json!({"hidden_count": 1}));
    let gate = h.gate();
    assert_eq!(
        gate.reasons,
        ["gate policy requires 1 hidden scenarios, but only 0 are eligible"]
    );
}

#[test]
fn review_shows_still_in_force_mode_accepted_expectations_and_omits_removed_ones() {
    let h = Calc::new(&[1, 2]);
    set_mode(&h, DecisionMode::Auto);
    let rev1 = propose(
        &h,
        1,
        json!({
            "bad": {
                "category": "must-change",
                "selector": {"scenario": id(1), "path": PATH},
                "expected": {"result": {"ok": 999999}}
            },
            "temp": may_differ(2)
        }),
    );
    assert_eq!(rev1.mode, Some(DecisionMode::Auto));
    set_mode(&h, DecisionMode::Ask);

    // Rev 2 keeps "bad" unchanged, drops "temp", and adds metadata.
    let rev2_doc = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 2,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "bad": {
                "category": "must-change",
                "selector": {"scenario": id(1), "path": PATH},
                "expected": {"result": {"ok": 999999}}
            }
        },
        "x-note": "tidy"
    });
    let rev2 = h
        .kernel()
        .propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: rev2_doc.to_string(),
            reason: "tidy".into(),
        })
        .unwrap()
        .proposal
        .id;
    let review = h.review(&rev2).review.join("\n");
    assert!(
        review.contains("accepted under auto") && review.contains("999999"),
        "{review}"
    );
    assert!(
        !review.contains(r#"accepted under auto in p-1: added rule "temp""#),
        "{review}"
    );

    // Even if the prior contract object is damaged/lost, review still notes mode-accepted history.
    let prior_digest = h
        .review(&rev2)
        .proposal
        .prior_contract_digest
        .flatten()
        .unwrap();
    h.lose(&prior_digest);
    let lost_prior_review = h.review(&rev2).review.join("\n");
    assert!(
        lost_prior_review.contains("accepted under auto"),
        "{lost_prior_review}"
    );

    // Policy: rev 1 (user: hidden_count=2) -> rev 2 (skip: hidden_count=0) -> rev 3 (ask: tidy).
    let h = Calc::new(&[1, 2, 3]);
    h.policy(1, json!({"hidden_count": 2}));
    set_mode(&h, DecisionMode::Skip);
    assert!(
        propose_policy(&h, 2, json!({"hidden_count": 0}))
            .decision
            .is_some()
    );
    set_mode(&h, DecisionMode::Ask);
    let keep_weak = propose_policy(&h, 3, json!({"hidden_count": 0, "x-note": "tidy"}))
        .proposal
        .id;
    let review = h.review(&keep_weak).review.join("\n");
    assert!(
        review.contains("accepted under skip") && review.contains("weakened: hidden_count 2 -> 0"),
        "{review}"
    );
    let restored = propose_policy(&h, 3, json!({"hidden_count": 2}))
        .proposal
        .id;
    let restored_review = h.review(&restored).review.join("\n");
    assert!(
        !restored_review.contains("accepted under skip"),
        "{restored_review}"
    );
}

#[test]
fn skip_mode_does_not_orphan_a_rerecord_by_also_accepting_a_removal() {
    // Case (a): waiting re-record followed by waiting remove-inputs.
    let h = Calc::new(&[1, 2, 3]);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let rerecord = h.record().pending.remove(0).proposal;
    let removal = h.propose_removal(&[1]).unwrap();
    assert_ne!(rerecord, removal);
    let preview = h
        .kernel()
        .would_accept(SetModeRequest {
            mode: DecisionMode::Skip,
        })
        .unwrap()
        .proposals;
    assert_eq!(preview, vec![rerecord.clone()]);
    let accepted: Vec<_> = set_mode(&h, DecisionMode::Skip)
        .accepted
        .into_iter()
        .map(|d| d.proposal)
        .collect();
    assert_eq!(accepted, vec![rerecord.clone()]);
    let pub_rec = h.record();
    assert_eq!(pub_rec.recorded.len(), 1);
    assert_eq!(
        pub_rec.recorded[0].proposal.as_deref(),
        Some(rerecord.as_str())
    );

    // Case (b): already user-approved re-record followed by waiting remove-inputs.
    let h = Calc::new(&[1, 2, 3]);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    let rerecord = h.record().pending.remove(0).proposal;
    h.decide(&rerecord, true).unwrap();
    let _removal = h.propose_removal(&[1]).unwrap();
    let preview = h
        .kernel()
        .would_accept(SetModeRequest {
            mode: DecisionMode::Skip,
        })
        .unwrap()
        .proposals;
    assert!(preview.is_empty(), "{preview:?}");
    let accepted = set_mode(&h, DecisionMode::Skip).accepted;
    assert!(accepted.is_empty(), "{accepted:?}");
    let pub_rec = h.record();
    assert_eq!(pub_rec.recorded.len(), 1);
    assert_eq!(
        pub_rec.recorded[0].proposal.as_deref(),
        Some(rerecord.as_str())
    );
}

#[test]
fn a_relaxed_setting_hiding_a_missed_must_change_or_new_requirement_is_counted() {
    // Case (a): must-change where target still matches baseline, hidden by auto messages: false.
    let mut h = Harness::new();
    h.original
        .borrow_mut()
        .insert("rejected".into(), (-1, "wrong argument".into()));
    h.set_target("rejected", -1, "wrong argument");
    h.record();
    let mut document: Json = serde_json::from_str(&contract(
        1,
        json!({"renamed": {
            "category": "must-change",
            "selector": {"scenario": multi_id(), "path": "rejected:$.result"},
            "expected": {"result": {"error": {"kind": "error", "message": "key not found"}}}
        }}),
    ))
    .unwrap();
    document["compare"]["messages"] = json!(true);
    let mine = h.propose_contract(&document.to_string()).unwrap();
    h.approve(&mine);
    assert!(!h.gate().event.passed);

    h.kernel
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    document["revision"] = json!(2);
    document["compare"]["messages"] = json!(false);
    h.propose_contract(&document.to_string()).unwrap();
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(
        gate.decisions.differences,
        Some(BTreeMap::from([(AcceptedBy::Auto, 1)]))
    );
    let report = report_object(&h, &gate.event);
    let point = report["arms"][0]["points"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["point"] == "rejected")
        .unwrap();
    assert_eq!(point["outcomes"][0]["status"], "meets-new-expectation");
    assert_eq!(point["outcomes"][0]["accepted_by"], "auto");

    // Case (b): new-requirement where target misses expected message, hidden by auto messages: false.
    let mut h = Harness::new();
    h.record();
    let req_scenario = Scenario::from_body(json!({
        "steps": [{"action": "new-req"}],
        "points": {"check": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let req_id = req_scenario.scenario_id.clone();
    h.extra_target.borrow_mut().insert(
        (req_id.clone(), "check".into()),
        Observation::from_json(
            &json!({"result": {"error": {"kind": "error", "message": "actual msg"}}}),
        )
        .unwrap(),
    );
    let mut doc = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": crate::UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "new_requirement_scenarios": [req_scenario.to_json()],
        "rules": {
            "req": {
                "category": "new-requirement",
                "selector": {"scenario": req_id, "path": "check:$"},
                "expected": {"result": {"error": {"kind": "error", "message": "expected msg"}}}
            }
        }
    });
    let p1 = h.propose_contract(&doc.to_string()).unwrap();
    h.approve(&p1);
    assert!(!h.gate().event.passed);

    h.kernel
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    doc["revision"] = json!(2);
    doc["compare"]["messages"] = json!(false);
    h.propose_contract(&doc.to_string()).unwrap();
    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(
        gate.decisions.differences,
        Some(BTreeMap::from([(AcceptedBy::Auto, 1)]))
    );
    let report = report_object(&h, &gate.event);
    let point = report["arms"][0]["points"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["point"] == "check")
        .unwrap();
    assert_eq!(point["outcomes"][0]["status"], "meets-requirement");
    assert_eq!(point["outcomes"][0]["accepted_by"], "auto");
}

#[test]
fn a_proposal_for_an_undiscovered_unit_can_still_be_reviewed_and_rejected() {
    let h = Calc::new(&[1]);
    h.units.borrow_mut().push("gone".into());
    h.kernel().discover().unwrap();
    let contract_id = propose_settings(&h, "gone", false).proposal.id;
    let policy_id = h
        .kernel()
        .propose_policy(ProposePolicyRequest {
            unit: "gone".into(),
            policy:
                json!({"schema": POLICY_SCHEMA, "unit": "gone", "revision": 1, "hidden_count": 0})
                    .to_string(),
            reason: "test".into(),
        })
        .unwrap()
        .proposal
        .id;

    // Rediscovery removes "gone".
    h.units.borrow_mut().pop();
    h.kernel().discover().unwrap();

    // Both review (`proposal`) and rejection (`decide(..., approve: false)`) succeed.
    for id in [contract_id, policy_id] {
        let reviewed = h.review(&id);
        assert_eq!(reviewed.proposal.unit, "gone");
        h.decide(&id, false).unwrap();
    }
}

#[test]
fn policy_review_flags_all_sealed_and_copy_scan_weakenings() {
    // 1. Dropping sealed.batch_size: 5, and with it the requirement, is weakened.
    let h = Calc::new(&[1, 2]);
    h.policy(1, json!({"sealed": {"batch_size": 5}}));
    let drop_sealed = propose_policy(&h, 2, json!({})).proposal.id;
    let review = h.review(&drop_sealed).review.join("\n");
    assert!(review.contains("weakened:"), "{review}");

    // 2. Reducing the default minimum to batch_size: 1 is weakened.
    let h = Calc::new(&[1, 2]);
    let reduce_sealed = propose_policy(&h, 1, json!({"sealed": {"batch_size": 1}}))
        .proposal
        .id;
    let review = h.review(&reduce_sealed).review.join("\n");
    assert!(review.contains("weakened:"), "{review}");

    // 3. copy_scan.ignore against tool defaults when prior is None.
    let h = Calc::new(&[1, 2]);
    *h.default_policy.borrow_mut() = Some(ata_types::policy::ToolPolicyDefaults {
        copy_scan: Some(ata_types::policy::ToolCopyScanDefaults {
            enabled: None,
            ignore: Some(vec!["vendor/a.rs".into()]),
        }),
        ..Default::default()
    });
    let same_ignore = propose_policy(&h, 1, json!({"copy_scan": {"ignore": ["vendor/a.rs"]}}))
        .proposal
        .id;
    let review_same = h.review(&same_ignore).review.join("\n");
    assert!(
        !review_same.contains("weakened: copy_scan.ignore"),
        "{review_same}"
    );
    let extra_ignore = propose_policy(
        &h,
        1,
        json!({"copy_scan": {"ignore": ["vendor/a.rs", "src/extra.rs"]}}),
    )
    .proposal
    .id;
    let review_extra = h.review(&extra_ignore).review.join("\n");
    assert!(
        review_extra.contains(r#"weakened: copy_scan.ignore added "src/extra.rs""#),
        "{review_extra}"
    );
    assert!(
        !review_extra.contains(r#"weakened: copy_scan.ignore added "vendor/a.rs""#),
        "{review_extra}"
    );
}
