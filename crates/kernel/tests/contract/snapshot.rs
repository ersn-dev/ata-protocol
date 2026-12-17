//! Snapshot lifecycle, provenance and channel enforcement.

use ata_compare::BuiltinComparator;
use ata_kernel::Kernel;
use ata_testkit::memory_store::MemoryStore;
use ata_types::api::*;
use ata_types::json::digest;
use ata_types::state::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::harness::*;
use crate::scripted_sides::*;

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
        }),
        Box::new(Target {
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
    assert_eq!(replaced.replaces, snap1_digest);
    assert_eq!(replaced.replacement_count, 1);

    let gate2 = kernel.gate(request()).unwrap();
    assert_eq!(gate2.tool.snapshot_digest, Some(snap2_digest.clone()));
    assert!(gate2.tool.snapshot_replaced);
    assert_eq!(gate2.tool.replacement_count, 1);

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
