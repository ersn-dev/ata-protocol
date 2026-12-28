//! Agent channel: projections of proposals, gates and comparisons, and sanitized
//! errors.

use crate::*;

#[test]
fn agent_projection_lists_only_current_authenticated_proposals_as_undecided() {
    let mut h = Harness::new();
    h.record();
    let waiting = |h: &mut Harness| -> Vec<Action> {
        let undecided = h.agent_status().decisions.undecided;
        undecided.iter().map(|entry| entry.action).collect()
    };
    assert_eq!(waiting(&mut h), []);

    let rejected = h.propose_contract(&contract(1, status_rules(421))).unwrap();
    assert_eq!(waiting(&mut h), [Action::SetContract]);
    h.decide(&rejected, false);
    assert_eq!(waiting(&mut h), []);

    let accepted = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.propose_contract(&contract(1, status_rules(423))).unwrap();
    h.approve(&accepted);
    assert_eq!(waiting(&mut h), [], "sibling contract is stale");

    // A staged replacement waits for the user.
    h.original_revision.set(2);
    assert_eq!(h.record().pending.len(), 1);
    assert_eq!(waiting(&mut h), [Action::ReRecord]);
    h.original_revision.set(1);

    h.propose_contract(&contract(2, status_rules(424))).unwrap();
    assert_eq!(waiting(&mut h), [Action::ReRecord, Action::SetContract]);
    // Losing local enrollment leaves the same undecided proposals unauthenticated.
    h.store.0.borrow_mut().key_unavailable = true;
    assert_eq!(waiting(&mut h), []);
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
    let payload = format!("{status:?}");
    assert!(!payload.contains(&gate.report_digest.unwrap()));

    h.store.0.borrow_mut().key_unavailable = true;
    let status = h.agent_status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert_eq!(status.last_gate, None);
    assert!(
        status
            .reasons
            .iter()
            .any(|reason| reason.contains("recovery is required")),
        "{status:?}"
    );
}

#[test]
fn agent_projection_preserves_error_codes_without_disclosing_side_or_object_details() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline_digest;
    for (prepare_fails, diagnostic) in [(true, "build failed"), (false, "driver crashed")] {
        h.prepare_fails.set(prepare_fails);
        *h.target_reply.borrow_mut() = TargetReply::Crash;
        let raw = h.kernel.compare(request()).unwrap_err();
        assert!(raw.message.contains(diagnostic));
        let err = ata_kernel::sanitize_agent_error(raw);
        assert_eq!(err.code, ErrorCode::SideFailure);
        assert!(!err.message.contains(diagnostic));
    }
    h.store.0.borrow_mut().objects.remove(&baseline);
    let raw = h.kernel.compare(request()).unwrap_err();
    let err = ata_kernel::sanitize_agent_error(raw);
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));
}

#[test]
fn agent_kernel_api_works_with_waiting_proposals_sanitizes_errors_and_refuses_decisions() {
    let mut h = Harness::new();
    let baseline = h.record().recorded.remove(0).baseline_digest;
    let id = h.propose_contract(&contract(1, json!({}))).unwrap();

    // Even a Kernel restricted to the agent channel refuses user-only decide/recover/set_mode.
    let mut agent = Kernel::new(
        Box::new(FakeOriginal {
            revision: h.original_revision.clone(),
            values: h.original.clone(),
            rejected: h.original_rejected.clone(),
            received: h.original_received.clone(),
            scenario_change: h.scenario_change.clone(),
            prerequisites: h.original_prerequisites.clone(),
        }),
        Box::new(Target {
            default_policy: Rc::default(),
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
    agent.restrict_to_agent();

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
    assert_eq!(
        agent.recover(crate::reviewed(&h.store)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );

    assert_eq!(
        agent
            .set_mode(SetModeRequest {
                mode: ata_types::decisions::DecisionMode::Skip
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );

    // A waiting proposal stops no work.
    agent.discover().unwrap();
    agent.record(RecordRequest { units: None }).unwrap();
    assert!(ata_kernel::agent_gate_response(&agent.gate(request()).unwrap()).passed);
    let proposed = agent
        .propose_contract(ProposeContractRequest {
            unit: UNIT.into(),
            contract: contract(1, json!({})),
            reason: "a second proposal".into(),
        })
        .unwrap();
    assert_eq!(
        (
            proposed.proposal.action,
            proposed.decision.and_then(|d| d.mode)
        ),
        (Action::SetContract, None)
    );
    let statuses = agent.agent_status(StatusRequest { unit: None }).unwrap();
    assert_eq!(statuses[0].decisions.undecided.len(), 2);

    // Approve via the user channel, then verify sanitized errors and redacted gate responses.
    h.approve(&id);
    h.prepare_fails.set(true);
    let err = ata_kernel::sanitize_agent_error(agent.compare(request()).unwrap_err());
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert!(!err.message.contains("build failed"));
    assert!(!ata_kernel::agent_gate_response(&agent.gate(request()).unwrap()).passed);

    h.prepare_fails.set(false);
    h.store.0.borrow_mut().objects.remove(&baseline);
    let err = ata_kernel::sanitize_agent_error(agent.compare(request()).unwrap_err());
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(!err.message.contains(&baseline));

    h.store.0.borrow_mut().locked = true;
    let err = ata_kernel::sanitize_agent_error(agent.gate(request()).unwrap_err());
    assert_eq!(err.code, ErrorCode::Locked);
    assert!(!err.message.contains("held"));
    h.store.0.borrow_mut().locked = false;
}
