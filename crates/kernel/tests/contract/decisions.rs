//! Decision modes: which proposals take effect without the user, and what reports still show of
//! them (state-and-trust §6.4 and §8, verification §4.5).

use std::collections::{BTreeMap, BTreeSet};

use ata_types::confidence::{ConfidenceLevel, ConfidenceRequest};
use ata_types::decisions::{AcceptedBy, DecisionMode, Decisions};
use ata_types::json::serde_json::Value as Json;
use ata_types::policy::POLICY_SCHEMA;
use ata_types::sealed::BaselineKind;

use crate::support::{Calc, UNIT, id, scenario, sealed_entry, unit};
use crate::*;

const PATH: &str = "after-call:$.result.ok";

fn set_mode(h: &Calc, mode: DecisionMode) -> SetModeResponse {
    h.kernel().set_mode(SetModeRequest { mode }).unwrap()
}

/// Propose a contract as an agent.
fn propose(h: &Calc, revision: u64, rules: Json) -> AgentProposalSummary {
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1", "unit": UNIT, "revision": revision,
        "compare": {"key_order": true, "messages": true}, "rules": rules,
    });
    h.agent_kernel()
        .agent_propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: contract.to_string(),
            reason: "cannot be ported".into(),
        })
        .unwrap()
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
    h.seal(vec![sealed_entry(9, 90, BaselineKind::Reproduced)]);
    h.returns(9, 90);
    assert!(h.gate().passed, "reveals input 9");
    set_mode(&h, DecisionMode::Skip);
    *h.orig_rev.borrow_mut() = "orig-2".into();
    h.orig_out.borrow_mut().insert(id(1), 99);
    h.target_out.borrow_mut().insert(id(1), 99);
    let events = h.events().len();
    let mut response = h
        .agent_kernel()
        .agent_record(RecordRequest { units: None })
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
fn after_a_rejection_the_mode_accepts_the_latest_proposal_that_is_left() {
    let h = Calc::new(&[1, 2]);
    propose(&h, 1, json!({"one": may_differ(1)}));
    let left = propose(&h, 1, json!({"two": may_differ(2)})).id;
    let rejected = propose(&h, 1, json!({})).id;
    h.decide(&rejected, false).unwrap();
    let accepted = set_mode(&h, DecisionMode::Auto).accepted;
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].proposal, left);
    assert_eq!(
        listed(&h.status().decisions),
        [(left.as_str(), AcceptedBy::Auto)]
    );
    // The rejected document loosened nothing, so asking for it again is no conflict.
    let again = propose(&h, 2, json!({}));
    assert_eq!(again.mode, Some(DecisionMode::Auto));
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

    h.kernel().recover().unwrap();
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
    h.kernel().recover().unwrap();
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
    let agent = kernel.agent_gate(unit()).unwrap();
    assert_eq!(
        agent.decisions.differences,
        Some(BTreeMap::from([(AcceptedBy::Auto, 2)]))
    );
    assert!(agent.hidden_not_counted);
    let status = kernel.agent_status(StatusRequest { unit: None }).unwrap();
    let confidence = kernel
        .agent_confidence(ConfidenceRequest { unit: None })
        .unwrap();
    let components = confidence.units[0].components.as_ref().unwrap();
    assert_eq!(
        components.decisions.as_ref().unwrap().differences,
        agent.decisions.differences
    );
    let texts = [
        h.report_json(&user).to_string(),
        format!("{agent:?}"),
        format!("{status:?}"),
        format!("{confidence:?}"),
        format!("{:?}", kernel.agent_snapshot(unit()).unwrap()),
        format!("{:?}", kernel.agent_compare(unit()).unwrap()),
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

    // The user's review names the inputs, and what a mode accepted in the document.
    let review = h.review(&waits).review.join("\n");
    let line = format!(
        r#"accepted under auto in {accepted}: added rule "named": may-differ {PATH} in input {}"#,
        id(hidden[0])
    );
    assert!(review.contains(&line), "{review}");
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
    let recorded = agent.agent_record(RecordRequest { units: None }).unwrap();
    assert_eq!(recorded.recorded[0].unit, UNIT);
    assert_eq!(h.baseline(), [1, 2, 3].map(id));
    h.add(&[4]).unwrap();
    let compared = agent.agent_compare(unit()).unwrap();
    assert_eq!(compared.counts()["mismatch"], 1);

    let gate = h.gate();
    assert!(!gate.passed, "the exact rule still counts");
    let decisions = reported(&h, &gate);
    assert!(decisions.accepted.is_empty());
    assert_eq!(decisions.undecided[0].proposal, waits.id);
    assert_eq!(decisions.differences, Some(BTreeMap::new()));
    let answer = agent.agent_gate(unit()).unwrap();
    assert!(!answer.passed && !answer.requires_human, "{answer:?}");
    assert_eq!(answer.next_command, None);

    h.decide(&waits.id, true).unwrap();
    assert!(h.gate().passed);
}

#[test]
fn confidence_names_the_decisions_of_its_gate() {
    let h = Calc::new(&[1, 2]);
    set_mode(&h, DecisionMode::Skip);
    h.propose_removal(&[1]).unwrap();
    h.gate();
    let summary = h
        .kernel()
        .confidence(ConfidenceRequest { unit: None })
        .unwrap()
        .units
        .remove(0);
    assert_ne!(summary.level, ConfidenceLevel::High);
    let decisions = summary.components.unwrap().decisions.unwrap();
    assert_eq!(listed(&decisions), [("p-1", AcceptedBy::Skip)]);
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
    let agent = h.agent_kernel().agent_gate(unit()).unwrap();
    assert_eq!(agent.reasons, gate.reasons);
    assert!(!agent.requires_human);
    h.decide(&proposal, true).unwrap();
    h.target_out.borrow_mut().insert(id(5), 77);
    assert!(h.gate().passed);
}

/// Reject `p-1`, then set `mode`.
fn rejected_then(h: &Calc, mode: DecisionMode) {
    h.decide("p-1", false).unwrap();
    assert!(set_mode(h, mode).accepted.is_empty());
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

#[test]
fn no_mode_accepts_a_rule_on_a_location_that_the_user_rejected() {
    let result = "after-call:$.result";
    let mut noted = may_differ(1);
    noted["x-note"] = json!("asked more politely");
    let one = || rule("may-differ", Some(1), PATH);
    // The rejected rule, the one proposed after it, and whether that asks for it again.
    let cases = [
        (one(), json!({"one": one()}), true),
        (one(), json!({"one": noted}), true),
        (one(), json!({"other-id": one()}), true),
        (
            one(),
            json!({"one": rule("may-differ", Some(1), result)}),
            true,
        ),
        (one(), json!({"one": rule("may-differ", None, PATH)}), true),
        (one(), json!({"one": rule("excluded", Some(1), PATH)}), true),
        (
            one(),
            json!({"one": rule("excluded", None, "after-call:$")}),
            true,
        ),
        (
            one(),
            json!({"one": rule("must-change", Some(1), PATH)}),
            true,
        ),
        // A wide rule split into narrow ones.
        (
            rule("may-differ", None, result),
            json!({"one": one()}),
            true,
        ),
        (one(), json!({"two": may_differ(2)}), false),
        (
            one(),
            json!({"one": rule("may-differ", Some(2), result)}),
            false,
        ),
    ];
    for (refused, asked, again) in cases {
        let h = Calc::new(&[1, 2]);
        propose(&h, 1, json!({"one": refused}));
        rejected_then(&h, DecisionMode::Auto);
        let answer = propose(&h, 1, asked.clone());
        let named = again.then(|| "p-1".to_owned());
        assert_eq!(answer.rejected_before, named, "{asked}");
        assert_eq!(answer.mode.is_none(), again, "{asked}");
        let decisions = reported(&h, &h.gate());
        assert_eq!(decisions.undecided.len(), usize::from(again), "{asked}");
        for waits in decisions.undecided {
            assert_eq!(waits.rejected_before, named);
        }
    }
}

#[test]
fn no_mode_relaxes_a_setting_or_drops_an_assertion_that_the_user_kept() {
    let ask = |h: &Calc, revision: u64, messages: bool, rules: Json| {
        let contract = json!({
            "schema": "urn:ata-protocol:schema:contract:1", "unit": UNIT, "revision": revision,
            "compare": {"key_order": true, "messages": messages}, "rules": rules,
        });
        let request = ProposeContractRequest {
            unit: UNIT.into(),
            contract: contract.to_string(),
            reason: "test".into(),
        };
        h.kernel().propose_contract(request).unwrap()
    };
    let h = Calc::new(&[1, 2]);
    ask(&h, 1, false, json!({}));
    rejected_then(&h, DecisionMode::Auto);
    let again = ask(&h, 1, false, json!({"two": may_differ(2)}));
    assert_eq!(again.rejected_before.as_deref(), Some("p-1"));
    assert!(
        ask(&h, 1, true, json!({"two": may_differ(2)}))
            .decision
            .is_some()
    );

    let h = Calc::new(&[1, 2]);
    let kept = rule("must-change", Some(1), PATH);
    let first = ask(&h, 1, true, json!({ "kept": kept })).proposal.id;
    h.decide(&first, true).unwrap();
    let dropped = ask(&h, 2, true, json!({})).proposal.id;
    h.decide(&dropped, false).unwrap();
    set_mode(&h, DecisionMode::Auto);
    let again = ask(&h, 2, true, json!({"two": may_differ(2)}));
    assert_eq!(again.rejected_before, Some(dropped));
    // A rule in force is not asked for again, not even under a new id.
    let renamed = ask(&h, 2, true, json!({"new-id": kept, "two": may_differ(2)}));
    assert!(renamed.decision.is_some());
}

#[test]
fn setting_a_mode_later_accepts_no_repetition_and_the_users_approval_lifts_the_rejection() {
    let h = Calc::new(&[1, 2]);
    let rules = json!({"one": may_differ(1)});
    propose(&h, 1, json!({"two": may_differ(2)}));
    let refused = propose(&h, 1, rules.clone()).id;
    propose(&h, 1, rules.clone());
    h.decide(&refused, false).unwrap();
    // The repetition waits, so it does not hold back the other proposal either.
    let accepted = set_mode(&h, DecisionMode::Auto).accepted;
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].proposal, "p-1");

    let h = Calc::new(&[1, 2]);
    propose(&h, 1, rules.clone());
    propose(&h, 1, rules.clone());
    rejected_then(&h, DecisionMode::Auto);
    h.record();
    let waits = h.status().decisions.undecided.remove(0);
    assert_eq!(waits.proposal, "p-2", "no later command accepts it");
    assert_eq!(waits.rejected_before.as_deref(), Some("p-1"));

    h.decide("p-2", true).unwrap();
    assert!(propose(&h, 2, json!({})).mode.is_some());
    assert!(
        propose(&h, 3, rules).mode.is_some(),
        "the user approved it since"
    );
    // Another category at the same place is something else than the user approved.
    let other = propose(&h, 4, json!({"one": rule("excluded", Some(1), PATH)}));
    assert_eq!(
        (other.mode, other.rejected_before),
        (Some(DecisionMode::Auto), None)
    );
}

#[test]
fn skip_weakens_no_policy_setting_that_the_user_kept() {
    let h = Calc::new(&[1, 2, 3, 4]);
    propose_policy(&h, 1, json!({"hidden_count": 3}));
    h.decide("p-1", true).unwrap();
    let refused = propose_policy(&h, 2, json!({"hidden_count": 0}))
        .proposal
        .id;
    h.decide(&refused, false).unwrap();
    set_mode(&h, DecisionMode::Skip);
    let less = propose_policy(&h, 2, json!({"hidden_count": 2}));
    assert_eq!(less.rejected_before.as_ref(), Some(&refused));
    assert!(less.decision.is_none());
    // Another setting may be weakened.
    let other = json!({"hidden_count": 3, "sealed": {"batch_size": 0}});
    assert!(propose_policy(&h, 2, other).decision.is_some());

    // What the user approves lifts the rejection only as far as it goes.
    let sealed = |hidden: u64| json!({"hidden_count": hidden, "sealed": {"batch_size": 0}});
    for (revision, hidden) in [(3, 2), (4, 0)] {
        let waits = propose_policy(&h, revision, sealed(hidden));
        assert_eq!(waits.rejected_before.as_ref(), Some(&refused), "{hidden}");
        h.decide(&waits.proposal.id, true).unwrap();
    }
    assert!(propose_policy(&h, 5, sealed(3)).decision.is_some());
    assert!(propose_policy(&h, 6, sealed(0)).decision.is_some());
}

#[test]
fn skip_neither_removes_nor_replaces_what_the_user_kept() {
    let h = Calc::new(&[1, 2, 3, 4]);
    h.propose_removal(&[1]).unwrap();
    rejected_then(&h, DecisionMode::Skip);
    let waits = h.propose_removal(&[1, 2]).unwrap();
    h.propose_removal(&[3]).unwrap();
    assert_eq!(h.baseline(), [1, 2, 4].map(id));
    h.decide(&waits, true).unwrap();
    h.add(&[1]).unwrap();
    h.propose_removal(&[1]).unwrap();
    assert_eq!(h.baseline(), [id(4)], "the user approved it since");

    let h = Calc::new(&[1, 2]);
    ask_for(&h, Action::ReRecord);
    rejected_then(&h, DecisionMode::Skip);
    let same = h.record().pending.remove(0);
    assert_eq!(same.rejected_before.as_deref(), Some("p-1"));
    h.orig_out.borrow_mut().insert(id(1), 99);
    let same_revision = h.record().pending.remove(0);
    assert_ne!(same_revision.candidate_digest, same.candidate_digest);
    assert_eq!(same_revision.rejected_before.as_deref(), Some("p-1"));
    *h.orig_rev.borrow_mut() = "orig-3".into();
    assert_eq!(h.record().recorded.len(), 1);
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
    h.kernel().recover().unwrap();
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
fn a_rejection_holds_when_a_rule_and_a_removal_name_the_same_input() {
    for category in ["may-differ", "excluded", "must-change"] {
        let named = || json!({"one": rule(category, Some(1), PATH)});
        let h = Calc::new(&[1, 2, 3]);
        h.propose_removal(&[1]).unwrap();
        rejected_then(&h, DecisionMode::Skip);
        let waits = propose(&h, 1, named());
        assert_eq!(waits.rejected_before.as_deref(), Some("p-1"), "{category}");
        assert_eq!(waits.mode, None);
        // Only a permission or an exclusion can cover every scenario.
        if category != "must-change" {
            let wide = propose(&h, 1, json!({"all": rule(category, None, PATH)}));
            assert!(wide.mode.is_some(), "{category}");
        }

        let h = Calc::new(&[1, 2, 3]);
        propose(&h, 1, named());
        rejected_then(&h, DecisionMode::Skip);
        h.propose_removal(&[2]).unwrap();
        let waits = h.propose_removal(&[1]).unwrap();
        assert_eq!(h.baseline(), [1, 3].map(id), "{category}");
        let undecided = h.status().decisions.undecided;
        assert_eq!(undecided[0].rejected_before.as_deref(), Some("p-1"));
        // The user's own removal lifts it.
        h.decide(&waits, true).unwrap();
        h.add(&[1]).unwrap();
        h.propose_removal(&[1]).unwrap();
        assert_eq!(h.baseline(), [id(3)]);
    }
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
