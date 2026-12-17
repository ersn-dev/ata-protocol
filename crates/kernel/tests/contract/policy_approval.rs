//! Gate policy proposal, approval, rejection and invalidation.

use ata_types::api::*;
use ata_types::json::digest;
use ata_types::json::serde_json::json;
use ata_types::state::*;

use crate::harness::*;
use crate::scripted_sides::*;

#[test]
fn gate_policy_approval_lifecycle_review_and_invalidation() {
    let mut h = Harness::new();
    h.record();
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    assert_eq!(h.status().policy_digest, None);

    // Wrong unit and invalid JSON are rejected.
    let bad_unit = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "other-unit",
        "revision": 1
    })
    .to_string();
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: bad_unit,
                reason: "wrong unit".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy:
                    r#"{"schema":"urn:ata-protocol:schema:policy:1","unit":"drafts","revision":0}"#
                        .into(),
                reason: "bad revision".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Propose initial policy v1 with hidden = 2 and two checks.
    let v1 = policy_doc(
        1,
        2,
        json!({
            "diff": {
                "kind": "differential",
                "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                "scenarios": "selection",
                "bound": ["policy", "baseline-set"]
            },
            "audit": {
                "kind": "x-audit",
                "checker": {"name": "auditor", "digest": digest("auditor-binary")},
                "scenarios": [multi_id()],
                "bound": ["policy"]
            }
        }),
    );
    let p1 = h
        .kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: v1,
            reason: "adopt initial gate policy".into(),
        })
        .unwrap()
        .proposal;
    assert_eq!(p1.action, Action::SetPolicy);
    let p1_digest = p1.policy_digest.clone().unwrap();
    assert_eq!(p1.prior_policy_digest, Some(None));

    // Pending policy proposal does not activate policy yet, but marks agent review.
    assert_eq!(h.status().policy_digest, None);
    assert!(h.agent_status().review);

    // Review shows initial adoption details and full canonical document.
    let review1 = h
        .kernel
        .proposal(ProposalRequest {
            proposal: p1.id.clone(),
        })
        .unwrap();
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.contains("old policy: none (initial adoption)"))
    );
    assert!(review1.review.iter().any(|l| l.contains(&p1_digest)));
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.contains("hidden_count: 0 -> 2"))
    );
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.starts_with("added check \"diff\":"))
    );
    assert!(
        review1
            .review
            .iter()
            .any(|l| l.starts_with("full document: "))
    );

    // Sibling v1 proposal becomes stale once p1 is approved.
    let sibling = h
        .kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: policy_doc(1, 1, json!({})),
            reason: "competing".into(),
        })
        .unwrap()
        .proposal;
    h.approve(&p1.id);
    let sibling_review = h
        .kernel
        .proposal(ProposalRequest {
            proposal: sibling.id.clone(),
        })
        .unwrap();
    assert_eq!(
        h.kernel
            .decide(DecideRequest {
                proposal: sibling.id,
                proposal_digest: sibling_review.proposal_digest,
                approve: true,
            })
            .unwrap_err()
            .code,
        ErrorCode::ProposalChanged
    );

    // Activating policy sets status().policy and invalidates the prior passing gate.
    let st = h.status();
    assert_eq!(st.policy_digest.as_deref(), Some(p1_digest.as_str()));
    assert_eq!(st.status, UnitStatus::Recorded);
    assert!(
        st.reasons.iter().any(|r| r == "policy changed since gate"),
        "{:?}",
        st.reasons
    );

    // Monotonic revision enforcement: v1 or v3 rejected while v1 is active.
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy_doc(1, 2, json!({})),
                reason: "repeat revision".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        h.kernel
            .propose_policy(ProposePolicyRequest {
                unit: UNIT.into(),
                policy: policy_doc(3, 2, json!({})),
                reason: "skipped revision".into(),
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // Revision v2 weakens hidden, drops a bound key, narrows scenarios, and removes a check.
    let v2 = policy_doc(
        2,
        1,
        json!({
            "diff": {
                "kind": "differential",
                "checker": {"name": "ext-diff", "digest": digest("ext-diff-binary")},
                "scenarios": [multi_id()],
                "bound": ["policy"]
            }
        }),
    );
    let p2 = h
        .kernel
        .propose_policy(ProposePolicyRequest {
            unit: UNIT.into(),
            policy: v2,
            reason: "relax policy".into(),
        })
        .unwrap()
        .proposal;
    assert_eq!(p2.prior_policy_digest, Some(Some(p1_digest.clone())));
    let review2 = h
        .kernel
        .proposal(ProposalRequest {
            proposal: p2.id.clone(),
        })
        .unwrap();
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: hidden count reduced")),
        "{:?}",
        review2.review
    );
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: check \"diff\" dropped bound key \"baseline-set\"")),
        "{:?}",
        review2.review
    );
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: check \"diff\" narrowed scenarios")),
        "{:?}",
        review2.review
    );
    assert!(
        review2
            .review
            .iter()
            .any(|l| l.contains("weakened: required check \"audit\" removed")),
        "{:?}",
        review2.review
    );
    assert!(
        !review2
            .review
            .iter()
            .any(|l| l.starts_with("full document: "))
    );

    // Losing key makes the historical policy unauthenticated in status.
    h.store.0.borrow_mut().key_unavailable = true;
    let untrusted = h.status();
    assert_eq!(untrusted.policy_digest, None);
    assert!(
        untrusted
            .reasons
            .iter()
            .any(|r| r.contains(&format!("historical policy {p1_digest} is unauthenticated"))),
        "{:?}",
        untrusted.reasons
    );
}

#[test]
fn gate_policy_rejection_allows_reproposal_and_regating_restores_verified() {
    let mut h = Harness::new();
    h.record();
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);

    let rejected = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
    h.decide(&rejected, false);
    assert_eq!(h.status().policy_digest, None);
    assert_eq!(h.status().status, UnitStatus::Verified);

    let accepted = h.propose_policy(&policy_doc(1, 1, json!({}))).unwrap();
    h.approve(&accepted);
    assert!(h.status().policy_digest.is_some());
    assert_eq!(h.status().status, UnitStatus::Recorded);

    let gate = h.gate();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(h.status().status, UnitStatus::Verified);
}
