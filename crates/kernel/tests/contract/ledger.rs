//! Trusted state: history authentication, recovery, status, snapshots, and state failures.

use crate::*;

#[test]
fn an_unreadable_approved_contract_is_a_state_failure_not_the_default() {
    for corrupt in [false, true] {
        let mut h = Harness::new();
        h.record();
        let id = h.propose_contract(&contract(1, json!({}))).unwrap();
        h.approve(&id);
        let address = h.status().contract_digest.unwrap();
        if corrupt {
            h.store
                .0
                .borrow_mut()
                .objects
                .insert(address.clone(), "{}".into());
        } else {
            h.store.0.borrow_mut().objects.remove(&address);
        }
        assert_eq!(
            h.kernel.compare(request()).unwrap_err().code,
            ErrorCode::InvalidStateFile
        );
        let gate = h.gate();
        assert!(!gate.event.passed);
        assert!(gate.event.contract_digest.is_none());
        let report = report_object(&h, &gate.event);
        assert_eq!(
            report["contract"],
            json!({"state": "approved", "digest": address})
        );
        assert!(report["bound"].get("contract").is_none());
        assert_eq!(report["kernel_checks"]["bindings"], "fail");
        assert_eq!(report["kernel_checks"]["baseline_reproduction"], "not-run");
    }
}

#[test]
fn unauthenticated_history_refuses_writes_and_recovery_needs_baseline_approval() {
    let mut h = Harness::new();
    h.record();
    let id = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&id);
    h.set_target("rejected", 422, "target-2");
    let gate = h.gate();
    assert!(gate.event.passed);
    let historical = gate.event.contract_digest.unwrap();
    // Roll back the last line (the passing gate) while the external pin stays.
    h.store.0.borrow_mut().log.pop();
    for err in [
        h.kernel.discover().unwrap_err(),
        h.kernel.record(RecordRequest { units: None }).unwrap_err(),
        h.kernel.gate(request()).unwrap_err(),
        h.propose_contract(&contract(1, json!({}))).unwrap_err(),
        h.kernel.baseline(request()).unwrap_err(),
    ] {
        assert_eq!(err.code, ErrorCode::UnauthenticatedHistory);
    }
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Discovered);
    assert!(status.reasons.iter().any(|r| r.contains("rolled back")));
    // Nothing is recorded when what was reviewed is no longer what is there.
    let lines = h.store.0.borrow().log.len();
    for change in [
        |request: &mut RecoverRequest| request.session = digest("another"),
        |request: &mut RecoverRequest| request.snapshot = Some(digest("another")),
    ] {
        let mut request = reviewed(&h.store);
        change(&mut request);
        let refused = h.kernel.recover(request).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidRequest);
        assert_eq!(h.store.0.borrow().log.len(), lines);
    }
    assert_eq!(
        h.kernel.recover(reviewed(&h.store)).unwrap().recovered,
        RecoveryReason::Rollback
    );
    assert_eq!(
        h.kernel.recover(reviewed(&h.store)).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    // Recovery neither keeps the unit list, nor elects a baseline, nor activates a contract.
    assert_eq!(
        h.kernel
            .record(RecordRequest {
                units: Some(vec![UNIT.into()])
            })
            .unwrap_err()
            .code,
        ErrorCode::UnknownUnit
    );
    h.kernel.discover().unwrap();
    let staged = h.record();
    assert!(
        staged.recorded.is_empty(),
        "first publication after recovery needs approval"
    );
    assert_eq!(h.status().contract_digest, None);
    let reviewed = h
        .kernel
        .proposal(ProposalRequest {
            proposal: staged.pending[0].proposal.clone(),
        })
        .unwrap();
    assert!(
        reviewed
            .review
            .iter()
            .any(|line| line.contains("unauthenticated"))
    );
    assert_eq!(reviewed.proposal.replaces, Some(None));
    h.approve(&staged.pending[0].proposal);
    assert_eq!(h.record().recorded.len(), 1);
    // The historical contract approval has no authority: 422 is a mismatch again.
    let gate = h.gate();
    assert!(!gate.event.passed);
    assert!(gate.event.contract_digest.is_none());
    let report = report_object(&h, &gate.event);
    assert_eq!(
        report["contract"],
        json!({"state": "unauthenticated", "digest": historical})
    );
    assert!(report["bound"].get("contract").is_none());
    // A strict pass after recovery still becomes verified without historical authority.
    h.set_target("rejected", 500, "req-2");
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    h.set_target("rejected", 422, "target-2");
    let again = h.propose_contract(&contract(1, status_rules(422))).unwrap();
    h.approve(&again);
    assert!(h.gate().event.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
}

#[test]
fn forged_decisions_in_trusted_history_are_invalid_state() {
    let mut h = Harness::new();
    h.record();
    let forged = Event::Approve(Decision {
        proposal: "p-9".into(),
        proposal_digest: digest("x"),
        at: AT.into(),
        mode: None,
    });
    h.store.lock().unwrap().commit(forged, Vec::new()).unwrap();
    assert_eq!(
        h.kernel.gate(request()).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn stale_original_revision_fails_and_lock_contention_propagates() {
    let mut h = Harness::new();
    h.record();
    h.original_revision.set(2);
    assert!(!h.gate().event.passed);
    let _held = h.store.lock().unwrap();
    assert_eq!(
        h.kernel
            .status(StatusRequest { unit: None })
            .unwrap_err()
            .code,
        ErrorCode::Locked
    );
}

#[test]
fn status_is_not_verified_when_gate_evidence_disappears() {
    // Review finding 4.
    let mut h = Harness::new();
    h.record();
    let gate = h.gate().event;
    assert!(gate.passed);
    assert_eq!(h.status().status, UnitStatus::Verified);
    let report = gate.report_digest.clone().unwrap();
    let text = h.store.0.borrow_mut().objects.remove(&report).unwrap();
    let status = h.status();
    assert_eq!(status.status, UnitStatus::Recorded);
    assert!(
        status
            .reasons
            .iter()
            .any(|r| r.contains("cannot be resolved")),
        "{:?}",
        status.reasons
    );
    h.store.0.borrow_mut().objects.insert(report, text);
    let observations = gate.observations_digest.unwrap();
    h.store.0.borrow_mut().objects.remove(&observations);
    assert_eq!(h.status().status, UnitStatus::Recorded);
}

#[test]
fn snapshot_lifecycle_provenance_and_channel_enforcement() {
    let store = MemoryStore::default();
    let original = Rc::new(RefCell::new(original_values()));
    let target_values = Rc::new(RefCell::new(original_values()));
    let mut kernel = Kernel::new(
        Box::new(FakeOriginal {
            revision: Rc::new(Cell::new(1)),
            values: original,
            rejected: Rc::new(RefCell::new(None)),
            received: Rc::new(RefCell::new(None)),
            scenario_change: Rc::new(Cell::new(ScenarioChange::None)),
            prerequisites: Rc::new(RefCell::new(BTreeMap::new())),
        }),
        Box::new(Target {
            default_policy: Rc::default(),
            prepare_fails: Rc::new(Cell::new(false)),
            prepare_calls: Rc::new(Cell::new(0)),
            revision: Rc::new(Cell::new(1)),
            values: target_values,
            extra_target: Rc::new(RefCell::new(BTreeMap::new())),
            target_reply: Rc::new(RefCell::new(TargetReply::Values)),
            run_calls: Rc::new(RefCell::new(Vec::new())),
            checkers: Rc::new(RefCell::new(Vec::new())),
            checkers_error: Rc::new(RefCell::new(None)),
            check_requests: Rc::new(RefCell::new(Vec::new())),
            run_check: Rc::new(RefCell::new(None)),
            default_compare: Rc::new(Cell::new(None)),
            prerequisites: Rc::new(RefCell::new(Ok(BTreeMap::new()))),
        }),
        Box::new(BuiltinComparator),
        Box::new(store.clone()),
        Box::new(|| AT.to_owned()),
    );

    let snap1_text = r#"{"files":[],"manifest":"sha256:0000000000000000000000000000000000000000000000000000000000000001","schema":"urn:ata-protocol:schema:tool-snapshot:0"}"#;
    let snap1_digest = digest(snap1_text);
    kernel
        .init(InitRequest {
            tool: None,
            manifest: Some("tools/local/ata-tool.json".into()),
            source: Some("original".into()),
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: true,
            initial_snapshot: Some(SnapshotCommit {
                snapshot_digest: snap1_digest.clone(),
                objects: vec![StagedObject::text(snap1_digest.clone(), snap1_text.into())],
            }),
        })
        .unwrap();
    kernel.discover().unwrap();
    kernel.record(RecordRequest { units: None }).unwrap();

    let gate1 = kernel.gate(request()).unwrap();
    assert!(gate1.event.passed);
    assert_eq!(gate1.source, "original");
    assert_eq!(
        gate1.tool,
        ToolProvenance {
            origin: ToolOrigin::Manifest,
            reference: "tools/local/ata-tool.json".into(),
            snapshotted: true,
            snapshot_digest: Some(snap1_digest.clone()),
            snapshot_replaced: false,
            replacement_count: 0,
        }
    );
    let status_before = kernel.status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status_before.units[0].status, UnitStatus::Verified);

    // Replace snapshot via local user channel.
    let snap2_text = r#"{"files":[],"manifest":"sha256:0000000000000000000000000000000000000000000000000000000000000002","schema":"urn:ata-protocol:schema:tool-snapshot:0"}"#;
    let snap2_digest = digest(snap2_text);
    let replaced = kernel
        .replace_snapshot(SnapshotRequest {
            commit: SnapshotCommit {
                snapshot_digest: snap2_digest.clone(),
                objects: vec![StagedObject::text(snap2_digest.clone(), snap2_text.into())],
            },
        })
        .unwrap();
    assert_eq!(replaced.snapshot_digest, snap2_digest);
    assert_eq!(replaced.replaces, Some(snap1_digest.clone()));
    assert_eq!(replaced.replacement_count, 1);

    // Replacing the snapshot makes the earlier passing gate stale immediately.
    let status_stale = kernel.status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status_stale.units[0].status, UnitStatus::Recorded);
    assert!(
        status_stale.units[0]
            .reasons
            .iter()
            .any(|r| r.contains("tool snapshot changed since gate")),
        "{:?}",
        status_stale.units[0].reasons
    );
    let summary_stale = kernel
        .gate_summary(ata_types::independence::GateSummaryRequest { unit: None })
        .unwrap();
    let stale_components = summary_stale.units[0].components.as_ref().unwrap();
    assert!(stale_components.stale);
    assert!(
        stale_components
            .stale_reasons
            .iter()
            .any(|r| r.contains("tool snapshot changed since gate")),
        "{:?}",
        stale_components.stale_reasons
    );

    let gate2 = kernel.gate(request()).unwrap();
    assert_eq!(gate2.tool.snapshot_digest, Some(snap2_digest.clone()));
    assert!(gate2.tool.snapshot_replaced);
    assert_eq!(gate2.tool.replacement_count, 1);
    let status_after = kernel.status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status_after.units[0].status, UnitStatus::Verified);

    // Pinned again after a recovery, the same copy is no replacement; another one is.
    store.0.borrow_mut().log.pop();
    kernel.recover(reviewed(&store)).unwrap();
    let pin = |kernel: &mut Kernel, digest: &String| {
        let commit = SnapshotCommit {
            snapshot_digest: digest.clone(),
            objects: Vec::new(),
        };
        kernel.replace_snapshot(SnapshotRequest { commit }).unwrap()
    };
    let again = pin(&mut kernel, &snap2_digest);
    assert_eq!(again.replaces, Some(snap2_digest.clone()));
    assert_eq!(again.replacement_count, 1);
    assert_eq!(pin(&mut kernel, &snap1_digest).replacement_count, 2);

    // Agent channel must NEVER be allowed to replace snapshots.
    kernel.restrict_to_agent();
    let err = kernel
        .replace_snapshot(SnapshotRequest {
            commit: SnapshotCommit {
                snapshot_digest: snap2_digest,
                objects: Vec::new(),
            },
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest);
}
