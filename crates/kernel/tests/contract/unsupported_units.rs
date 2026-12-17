//! Source units the target does not support.

use ata_compare::BuiltinComparator;
use ata_kernel::Kernel;
use ata_testkit::memory_store::MemoryStore;
use ata_types::api::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::harness::*;
use crate::scripted_sides::*;

#[test]
fn unsupported_source_unit_is_skipped_on_bulk_record_and_refused_on_explicit_ops() {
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
        Box::new(store),
        Box::new(|| AT.to_owned()),
    );

    // Pin session to "other-src" while FakeOriginal discovers UNIT with source "original".
    kernel
        .init(InitRequest {
            tool: Some("test".into()),
            manifest: None,
            source: Some("other-src".into()),
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: false,
            initial_snapshot: None,
        })
        .unwrap();
    kernel.discover().unwrap();

    let status = kernel.status(StatusRequest { unit: None }).unwrap();
    assert_eq!(status.units.len(), 1);
    assert_eq!(status.units[0].status, UnitStatus::NotSupported);
    assert_eq!(status.units[0].source, "original");
    assert!(
        status.units[0].reasons[0].contains("session is pinned to source `other-src`"),
        "{:?}",
        status.units[0].reasons
    );

    // Bulk record skips unsupported units.
    let bulk = kernel.record(RecordRequest { units: None }).unwrap();
    assert!(bulk.recorded.is_empty());
    assert!(bulk.pending.is_empty());

    // Explicit operations return UnsupportedSource.
    assert_eq!(
        kernel
            .record(RecordRequest {
                units: Some(vec![UNIT.into()])
            })
            .unwrap_err()
            .code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.gate(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.compare(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.files(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );
    assert_eq!(
        kernel.baseline(request()).unwrap_err().code,
        ErrorCode::UnsupportedSource
    );

    // Agent status reports NotSupported with reason, and agent_snapshot does not run compare.
    let agent_states = kernel.agent_status(StatusRequest { unit: None }).unwrap();
    assert_eq!(agent_states[0].status, UnitStatus::NotSupported);
    assert!(!agent_states[0].reasons.is_empty());
    let snap = kernel.agent_snapshot(request()).unwrap();
    assert_eq!(snap.state.status, UnitStatus::NotSupported);
    assert!(snap.comparison.is_none());
}
