//! Proposal reviews and decisions: contract and policy approval, revision invalidation,
//! and baseline replacement.

use crate::*;

#[test]
fn contract_approval_binds_the_current_prior_and_revisions_invalidate_verdicts() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    let rival = h.propose_contract(&contract(1, json!({}))).unwrap();
    h.approve(&first);
    // The rival was proposed against no contract; that prior is no longer current.
    let reviewed = h
        .kernel
        .proposal(ProposalRequest {
            proposal: rival.clone(),
        })
        .unwrap();
    let err = h
        .kernel
        .decide(DecideRequest {
            proposal: rival,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ProposalChanged);
    h.set_target("rejected", 422, "target-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    // Version must increment by one; a metadata-only revision still invalidates the gate.
    assert!(h.propose_contract(&contract(3, status_rules(422))).is_err());
    let mut revised: serde_json::Value =
        serde_json::from_str(&contract(2, status_rules(422))).unwrap();
    revised["x-note"] = json!("metadata only");
    let second = h.propose_contract(&revised.to_string()).unwrap();
    h.approve(&second);
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("contract changed"))
    );
}

#[test]
fn replacing_a_baseline_requires_approval_even_for_identical_content() {
    let mut h = Harness::new();
    let first = h.record().recorded[0].baseline_digest.clone();
    let staged = h.record();
    assert!(staged.recorded.is_empty());
    assert_eq!(staged.pending[0].candidate_digest, first);
    // Recording again reuses the pending proposal instead of minting another.
    assert_eq!(h.record().pending[0].proposal, staged.pending[0].proposal);
    assert!(h.gate().event.passed);
    h.approve(&staged.pending[0].proposal);
    let published = h.record();
    assert_eq!(published.recorded[0].baseline_digest, first);
    // An intervening publication invalidates the gate even with identical bytes.
    assert!(
        h.status()
            .reasons
            .iter()
            .any(|r| r.contains("baseline changed"))
    );
    // The approval was consumed.
    assert!(!h.record().pending.is_empty());
}

#[test]
fn contract_review_refuses_noncanonical_objects_even_at_their_correct_hash() {
    let mut h = Harness::new();
    let text = format!("{}\n", contract(1, status_rules(422)));
    let address = digest(&text);
    h.store
        .lock()
        .unwrap()
        .commit(
            Event::Propose(Proposal {
                id: "p-1".into(),
                at: AT.into(),
                unit: UNIT.into(),
                action: Action::SetContract,
                candidate_digest: None,
                replaces: None,
                contract_digest: Some(address.clone()),
                prior_contract_digest: Some(None),
                policy_digest: None,
                prior_policy_digest: None,
                reason: "review".into(),
            }),
            vec![StagedObject::text(address, text)],
        )
        .unwrap();
    let err = h
        .kernel
        .proposal(ProposalRequest {
            proposal: "p-1".into(),
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(err.message.contains("not canonical"), "{err}");
}

#[test]
fn contract_revision_review_shows_old_and_new_assertions() {
    // Review finding 5: 422 back to 500 under the same rule id must be visible.
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let mut rules = status_rules(500);
    rules["request-id"]["category"] = json!("excluded");
    rules.as_object_mut().unwrap().remove("request-id");
    let second = h.propose_contract(&contract(2, rules)).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review
        .join("\n");
    assert!(review.contains("old: must-change"), "{review}");
    assert!(
        review.contains(r#"expecting {"result":{"ok":{"$map":[["status",422]]}}}"#),
        "{review}"
    );
    assert!(
        review.contains(r#"expecting {"result":{"ok":{"$map":[["status",500]]}}}"#),
        "{review}"
    );
    assert!(review.contains("removed rule \"request-id\""), "{review}");
    assert!(review.contains("compare settings"), "{review}");
}

#[test]
fn contract_revision_review_identifies_a_removed_assertion() {
    let mut h = Harness::new();
    h.record();
    let first = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&first);
    let second = h.propose_contract(&contract(2, json!({}))).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: second })
        .unwrap()
        .review;
    let removed = review
        .iter()
        .find(|line| line.starts_with(r#"removed rule "status": "#))
        .unwrap();
    assert!(
        removed.contains(&format!(
            r#"must-change rejected:$.result.ok{{"status"}} in {} expecting {{"result":{{"ok":{{"$map":[["status",422]]}}}}}}"#,
            multi_id()
        )),
        "{removed}"
    );
    assert!(removed.contains("weakened"), "{removed}");
}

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

#[test]
fn contract_review_notes_error_native_relaxation_and_rejects_native_selector_when_disabled() {
    let mut h = Harness::new();
    h.record();

    let invalid = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": false},
        "rules": {
            "native-rule": {
                "category": "may-differ",
                "selector": {"path": "rejected:$.result.error.native"}
            }
        }
    });
    let err = h.propose_contract(&invalid.to_string()).unwrap_err();
    assert!(err.message.contains("native selector"), "{err:?}");

    let relaxed = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": true, "messages": true, "error_native": false},
        "rules": {}
    });
    let id = h.propose_contract(&relaxed.to_string()).unwrap();
    let review = h
        .kernel
        .proposal(ProposalRequest { proposal: id })
        .unwrap()
        .review
        .join("\n");
    assert!(review.contains("error_native true -> false"), "{review}");
    assert!(
        review.contains("relaxed: native error names are no longer compared"),
        "{review}"
    );
}
