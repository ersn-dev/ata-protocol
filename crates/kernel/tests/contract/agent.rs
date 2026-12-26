//! Agent channel: projections of proposals, gates and comparisons, review guards, and
//! sanitized errors.

use crate::*;

#[test]
fn agent_projection_only_marks_current_authenticated_proposals_for_review() {
    let mut h = Harness::new();
    h.record();
    assert!(!h.agent_status().review);

    let rejected = h.propose_contract(&contract(1, status_rules(421))).unwrap();
    assert!(h.agent_status().review);
    h.decide(&rejected, false);
    assert!(!h.agent_status().review);

    let accepted = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.propose_contract(&contract(1, status_rules(423))).unwrap();
    h.approve(&accepted);
    assert!(!h.agent_status().review, "sibling contract is stale");

    // A staged replacement waits for the user, but the agent does not wait for it.
    h.original_revision.set(2);
    assert_eq!(h.record().pending.len(), 1);
    let status = h.agent_status();
    assert!(!status.review && !status.requires_human, "{status:?}");
    assert_eq!(status.pending_proposal, None);
    h.original_revision.set(1);

    h.propose_contract(&contract(2, status_rules(424))).unwrap();
    assert!(h.agent_status().review);
    // Losing local enrollment leaves the same undecided proposal unauthenticated.
    h.store.0.borrow_mut().key_unavailable = true;
    assert!(!h.agent_status().review);
}

#[test]
fn agent_projection_reports_only_the_latest_authenticated_gate_outcome() {
    let mut h = Harness::new();
    assert_eq!(h.agent_status().last_gate, None);
    h.record();
    assert!(h.gate().event.passed);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Verified);
    assert_eq!(status.last_gate, Some(true));
    h.original_revision.set(2);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.last_gate, Some(true), "not a freshness claim");
    let gate = h.gate().event;
    assert_eq!(gate.reasons, ["stale original revision"]);
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert_eq!(status.last_gate, Some(false));
    // The reason itself carries the way out, so the agent neither waits nor gates in a loop.
    let [reason] = status.reasons.as_slice() else {
        panic!("{:?}", status.reasons);
    };
    assert!(
        reason.contains("restoring it settles this") && reason.contains("other work goes on"),
        "{reason}"
    );
    assert!(!status.requires_human);
    assert_eq!(status.next_command, None);
    let payload = format!("{status:?}");
    assert!(!payload.contains(&gate.report_digest.unwrap()));

    h.store.0.borrow_mut().key_unavailable = true;
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert_eq!(status.last_gate, None);
    assert!(status.requires_human);
    assert_eq!(status.next_command.as_deref(), Some("ata recover"));
}

#[test]
fn agent_projection_keeps_visible_differences_without_raw_comparison_diagnostics() {
    let mut h = Harness::new();
    h.record();
    let approved = h.propose_contract(&contract(1, status_rules(500))).unwrap();
    h.approve(&approved);
    h.set_target("rejected", 422, "target-2");
    let user = h.kernel.compare(request()).unwrap();
    assert!(!user.comparison.warnings.is_empty());
    let agent = h.kernel.agent_compare(request()).unwrap();
    assert!(agent.warnings.is_empty());
    let point = agent.points.iter().find(|p| p.point == "rejected").unwrap();
    assert_eq!(point.scenario_id, multi_id());
    let diff = &point
        .outcomes
        .iter()
        .find(|outcome| outcome.category == ata_types::contract::Category::MustChange)
        .unwrap()
        .differences[0];
    assert_eq!(diff.path, "rejected:$.result.ok{\"status\"}");
    assert_eq!(diff.expected.as_deref(), Some("500"));
    assert_eq!(diff.actual.as_deref(), Some("422"));
    let text = agent.to_json().to_string();
    assert!(!text.contains(user.baseline_digest.as_deref().unwrap()));
    assert!(!text.contains(user.contract_digest.as_deref().unwrap()));

    *h.target_reply.borrow_mut() = TargetReply::Fail;
    assert_eq!(
        h.kernel.compare(request()).unwrap().comparison.failures[0].1,
        "connection dropped"
    );
    let agent = h.kernel.agent_compare(request()).unwrap();
    assert_eq!(
        statuses(&agent, "rejected"),
        ["missing", "missing", "missing"]
    );
    assert!(agent.failures.is_empty());

    let unknown_scenario = digest("not a planned scenario");
    *h.target_reply.borrow_mut() = TargetReply::WireRecord(PointObservation::new(
        unknown_scenario.clone(),
        "rejected".into(),
        observation(422, "target-2"),
    ));
    let agent = h.kernel.agent_compare(request()).unwrap();
    assert_eq!(
        agent.unexpected[0].kind,
        ata_types::compare::UnexpectedKind::Extra
    );
    assert!(!agent.complete());
    assert!(!agent.to_json().to_string().contains(&unknown_scenario));
}

#[test]
fn agent_projection_preserves_error_codes_without_disclosing_side_or_object_details() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline_digest;
    for (prepare_fails, diagnostic) in [(true, "build failed"), (false, "driver crashed")] {
        h.prepare_fails.set(prepare_fails);
        *h.target_reply.borrow_mut() = TargetReply::Crash;
        assert!(
            h.kernel
                .compare(request())
                .unwrap_err()
                .message
                .contains(diagnostic)
        );
        let err = h.kernel.agent_compare(request()).unwrap_err();
        assert_eq!(err.code, ErrorCode::SideFailure);
        assert!(!err.message.contains(diagnostic));
    }
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = h.kernel.agent_compare(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));
}

#[test]
fn agent_kernel_api_enforces_review_guards_and_sanitizes_errors_while_refusing_decisions() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline_digest;
    let id = h.propose_contract(&contract(1, json!({}))).unwrap();

    // Even a Kernel constructed directly for the agent channel refuses user-only decide/recover.
    let mut agent = Kernel::new_agent(
        Box::new(FakeOriginal {
            revision: h.original_revision.clone(),
            values: h.original.clone(),
            rejected: h.original_rejected.clone(),
            received: h.original_received.clone(),
            scenario_change: h.scenario_change.clone(),
            prerequisites: h.original_prerequisites.clone(),
        }),
        Box::new(Target {
            prepare_fails: h.prepare_fails.clone(),
            prepare_calls: h.prepare_calls.clone(),
            revision: h.target_revision.clone(),
            values: h.target_values.clone(),
            extra_target: h.extra_target.clone(),
            target_reply: h.target_reply.clone(),
            run_calls: h.run_calls.clone(),
            checkers: h.checkers.clone(),
            checkers_error: h.checkers_error.clone(),
            check_requests: h.check_requests.clone(),
            run_check: h.run_check.clone(),
            default_compare: h.default_compare.clone(),
            prerequisites: h.target_prerequisites.clone(),
        }),
        Box::new(BuiltinComparator),
        Box::new(h.store.clone()),
        Box::new(|| AT.to_owned()),
    );

    let reviewed = agent
        .proposal(ProposalRequest {
            proposal: id.clone(),
        })
        .unwrap();
    assert_eq!(
        agent
            .decide(DecideRequest {
                proposal: id.clone(),
                proposal_digest: reviewed.proposal_digest,
                approve: true,
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(agent.recover().unwrap_err().code, ErrorCode::InvalidRequest);

    // During pending review, AgentKernelApi work methods enforce ReviewRequired.
    assert_eq!(
        agent.agent_discover().unwrap_err().code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent
            .agent_record(RecordRequest { units: None })
            .unwrap_err()
            .code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent.agent_files(request()).unwrap_err().code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        agent.agent_gate(request()).unwrap_err().code,
        ErrorCode::ReviewRequired
    );

    // AgentKernelApi::agent_propose_contract and agent_status remain available in review without leaking digests.
    let summary = agent
        .agent_propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: contract(1, json!({})),
            reason: "agent proposal in review".into(),
        })
        .unwrap();
    assert_eq!(summary.action, Action::SetContract);
    let statuses = agent.agent_status(StatusRequest { unit: None }).unwrap();
    assert!(statuses[0].review);

    // Approve via the user channel, then verify sanitized errors and redacted gate responses.
    h.approve(&id);
    h.prepare_fails.set(true);
    let err = agent.agent_compare(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert!(!err.message.contains("build failed"));
    assert!(!agent.agent_gate(request()).unwrap().passed);

    h.prepare_fails.set(false);
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = agent.agent_compare(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));

    h.store.0.borrow_mut().locked = true;
    let err = agent.agent_gate(request()).unwrap_err();
    assert_eq!(err.code, ErrorCode::Locked);
    assert!(!err.message.contains("held"));
    h.store.0.borrow_mut().locked = false;
}
