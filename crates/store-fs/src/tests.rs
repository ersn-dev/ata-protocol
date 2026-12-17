//! Unit tests for the filesystem store: locking, enrollment, crash-safe appends, and state layout.

use super::*;
use ata_types::state::{RecordEntry, RecordEvent};

const AT: &str = "2026-12-04T12:00:00Z";

struct Workspace {
    temp: PathBuf,
    root: PathBuf,
    keys: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let temp = env::temp_dir().join(format!("ata-store-test-{}", random_hex::<16>().unwrap()));
        let root = temp.join("project");
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            keys: temp.join("keys"),
            temp,
        }
    }

    fn store(&self) -> FsStore {
        FsStore::with_key_dir(self.root.clone(), self.keys.clone())
    }
    fn path(&self, file: &str) -> PathBuf {
        self.root.join(".ata").join(file)
    }

    fn init(&self) -> Session {
        self.store()
            .lock()
            .unwrap()
            .initialize(SessionConfig {
                tool: Some("test".into()),
                manifest: None,
                source: None,
                target: "target".into(),
                workspace: "migrated".into(),
                snapshot: true,
            })
            .unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.temp).unwrap();
    }
}

/// Staged object whose digest matches `text`.
fn staged(text: &str) -> StagedObject {
    StagedObject::text(digest(text), text.into())
}

/// One baseline publication whose object is `text`.
fn publish(text: &str) -> Event {
    record(&[("u", text)])
}

fn record(traces: &[(&str, &str)]) -> Event {
    Event::Record(RecordEvent {
        at: AT.into(),
        baselines: traces
            .iter()
            .map(|(unit, text)| RecordEntry {
                unit: (*unit).into(),
                source: None,
                baseline_digest: digest(text),
                approval: None,
            })
            .collect(),
    })
}

#[test]
fn lock_and_enrolled_authority_are_bound_to_the_canonical_checkout() {
    let ws = Workspace::new();
    ws.init();
    let original = ws.store();
    let mut tx = original.transaction().unwrap();
    let local = tx.local_paths().unwrap();
    assert_eq!(fs::metadata(&local.key).unwrap().len(), 32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&local.key).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let line = tx.commit(publish("idl"), vec![staged("idl")]).unwrap();
    let pinned = fs::read_to_string(&local.head).unwrap();
    assert_eq!(pinned, line.head().to_canonical());
    match ws.store().lock() {
        Err(err) => assert_eq!(err.code, ErrorCode::Locked),
        Ok(_) => panic!("project lock was not exclusive"),
    }
    drop(tx);

    let copy_root = ws.temp.join("copy");
    let copy_state = copy_root.join(".ata");
    fs::create_dir_all(&copy_state).unwrap();
    for name in ["session.json", "log.jsonl"] {
        fs::copy(ws.path(name), copy_state.join(name)).unwrap();
    }
    let copy = FsStore::with_key_dir(copy_root, ws.keys.clone());
    let mut tx = copy.transaction().unwrap();
    let history = tx.history().unwrap();
    assert_eq!(history.recovery, Some(RecoveryReason::UnknownKey));
    assert!(!history.trusts(1));
    tx.recover(AT.into()).unwrap();
    let history = tx.history().unwrap();
    assert!(!history.trusts(1));
    assert!(history.trusts(2));
    assert_eq!(fs::read_to_string(local.head).unwrap(), pinned);
    assert!(original.transaction().unwrap().history().unwrap().trusts(1));
}

#[cfg(unix)]
#[test]
fn a_child_holding_the_lock_descriptor_does_not_hold_the_lock() {
    use rustix::io::{FdFlags, fcntl_setfd};
    let ws = Workspace::new();
    ws.init();
    let tx = ws.store().transaction().unwrap();
    // Every forked child holds the descriptor until it execs; this one keeps it for good.
    fcntl_setfd(tx._lock.file.as_ref().unwrap(), FdFlags::empty()).unwrap();
    let mut child = std::process::Command::new("sleep")
        .arg("5")
        .spawn()
        .unwrap();
    drop(tx);
    let reacquired = ws.store().transaction();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(reacquired.is_ok(), "{:?}", reacquired.err());
}

#[test]
fn only_durable_log_append_publishes_a_whole_batch_at_every_crash_boundary() {
    for boundary in [
        Boundary::ObjectTempSynced,
        Boundary::ObjectRenamed,
        Boundary::ObjectDirectorySynced,
        Boundary::LogTorn,
        Boundary::LogSynced,
        Boundary::HeadPinned,
    ] {
        let ws = Workspace::new();
        ws.init();
        let mut tx = ws.store().transaction().unwrap();
        let old = record(&[("a", "old-a"), ("b", "old-b")]);
        let old_line = tx
            .commit(old, vec![staged("old-a"), staged("old-b")])
            .unwrap();
        let new = record(&[("a", "new-a"), ("b", "new-b")]);
        tx.crash = Some(boundary);
        assert_eq!(
            tx.commit(new.clone(), vec![staged("new-a"), staged("new-b")])
                .unwrap_err()
                .code,
            ErrorCode::StorageFailure
        );
        drop(tx);

        let mut restarted = ws.store().transaction().unwrap();
        let history = restarted.history().unwrap();
        let complete = matches!(boundary, Boundary::LogSynced | Boundary::HeadPinned);
        assert_eq!(
            history.events.len(),
            if complete { 2 } else { 1 },
            "{boundary:?}"
        );
        assert_eq!(history.events[0], old_line);
        assert_eq!(
            restarted.object(digest("old-a")).unwrap().as_deref(),
            Some("old-a")
        );
        assert_eq!(
            restarted.object(digest("old-b")).unwrap().as_deref(),
            Some("old-b")
        );
        if complete {
            assert_eq!(history.events[1].event, new);
            assert_eq!(
                restarted.object(digest("new-a")).unwrap().as_deref(),
                Some("new-a")
            );
            assert_eq!(
                restarted.object(digest("new-b")).unwrap().as_deref(),
                Some("new-b")
            );
        } else {
            // Reuse any orphaned immutable objects and replace only the torn tail, if one exists.
            let retried = restarted
                .commit(new, vec![staged("new-a"), staged("new-b")])
                .unwrap();
            assert_eq!(
                retried.prev_digest.as_deref(),
                Some(old_line.head().digest.as_str())
            );
        }
        let final_history = restarted.history().unwrap();
        let head_path = restarted.local_paths().unwrap().head;
        assert_eq!(
            fs::read_to_string(head_path).unwrap(),
            final_history.head().unwrap().to_canonical()
        );
        assert!(final_history.trusts(2));
    }
}

#[test]
fn a_retry_reusing_an_unsynced_object_syncs_it_before_the_log_references_it() {
    let ws = Workspace::new();
    ws.init();
    let event = publish("orphan");
    let mut tx = ws.store().transaction().unwrap();
    tx.crash = Some(Boundary::ObjectRenamed);
    let err = tx
        .commit(event.clone(), vec![staged("orphan")])
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::StorageFailure);
    drop(tx);

    // The object exists now, so the retry reuses it; its directory entry may still be volatile.
    let mut retry = ws.store().transaction().unwrap();
    retry.crash = Some(Boundary::ObjectDirectorySynced);
    let err = retry
        .commit(event.clone(), vec![staged("orphan")])
        .unwrap_err();
    assert_eq!(err.message, "interrupted after ObjectDirectorySynced");
    assert!(retry.history().unwrap().events.is_empty());
    retry.crash = None;
    retry.commit(event, vec![staged("orphan")]).unwrap();
    assert_eq!(retry.history().unwrap().events.len(), 1);
}

#[test]
fn initialization_keeps_checkouts_from_converting_state_line_endings() {
    let ws = Workspace::new();
    ws.init();
    assert_eq!(
        fs::read_to_string(ws.path(".gitattributes")).unwrap(),
        "* -text\n"
    );
}

#[test]
fn interior_corruption_is_an_error_but_recovery_survives_an_unpinned_append() {
    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().transaction().unwrap();
    let first = tx.commit(publish("first"), vec![staged("first")]).unwrap();
    let second = tx
        .commit(publish("second"), vec![staged("second")])
        .unwrap();
    let log = ws.path("log.jsonl");
    fs::write(&log, format!("garbage\n{}\n", second.to_canonical())).unwrap();
    assert_eq!(tx.history().unwrap_err().code, ErrorCode::InvalidStateFile);
    drop(tx);

    fs::write(&log, format!("{}\n", first.to_canonical())).unwrap();
    let mut tx = ws.store().transaction().unwrap();
    assert_eq!(
        tx.history().unwrap().recovery,
        Some(RecoveryReason::Rollback)
    );
    tx.crash = Some(Boundary::LogSynced);
    assert_eq!(
        tx.recover(AT.into()).unwrap_err().code,
        ErrorCode::StorageFailure
    );
    drop(tx);

    let mut tx = ws.store().transaction().unwrap();
    let history = tx.history().unwrap();
    assert!(!history.trusts(1));
    assert!(history.trusts(2));
    let Event::Recover(recovery) = &history.events[1].event else {
        panic!("expected recovery boundary");
    };
    assert_eq!(recovery.replaces.as_ref(), Some(&second.head()));
    assert_eq!(recovery.reason, RecoveryReason::Rollback);
    assert_eq!(
        fs::read_to_string(tx.local_paths().unwrap().head).unwrap(),
        history.head().unwrap().to_canonical()
    );
}

#[test]
fn a_modified_digest_named_object_is_not_read_or_overwritten() {
    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().transaction().unwrap();
    let text = "canonical IDL";
    let expected = digest(text);
    tx.commit(publish(text), vec![staged(text)]).unwrap();
    let path = ws.path(&format!("objects/{}", &expected[7..]));
    fs::write(&path, "tampered").unwrap();
    assert_eq!(
        tx.object(expected).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        tx.commit(publish(text), vec![staged(text)])
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "tampered");

    // A staged object whose digest disagrees with its contents is rejected as an invalid request.
    let mismatched = StagedObject::text(digest("other"), "actual".into());
    assert_eq!(
        tx.commit(publish("other"), vec![mismatched])
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[test]
fn local_authority_directory_must_be_outside_the_checkout() {
    let ws = Workspace::new();
    let cases = [
        ws.root.clone(),
        ws.root.join(".ata/keys"),
        ws.root.join("nested/authority"),
        ws.temp.join("outside/../project/keys"),
    ];
    for inside in cases {
        let store = FsStore::with_key_dir(ws.root.clone(), inside.clone());
        let err = store.lock().unwrap().session().expect_err(&format!(
            "authority inside checkout allowed: {}",
            inside.display()
        ));
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = ws.temp.join("authority-link");
        symlink(&ws.root, &link).unwrap();
        let store = FsStore::with_key_dir(ws.root.clone(), link.join("keys"));
        let err = store.lock().unwrap().session().unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);

        // `..` leaves a symbolic link's target, not the link: lexically outside, really inside.
        fs::create_dir_all(ws.root.join("nested/deeper")).unwrap();
        let into_checkout = ws.temp.join("nested-link");
        symlink(ws.root.join("nested/deeper"), &into_checkout).unwrap();
        let store = FsStore::with_key_dir(ws.root.clone(), into_checkout.join("../keys"));
        let err = store.lock().unwrap().session().unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);

        // And the reverse: lexically inside the checkout, really outside it.
        fs::create_dir_all(ws.temp.join("elsewhere/deeper")).unwrap();
        let out_of_checkout = ws.root.join("outside-link");
        symlink(ws.temp.join("elsewhere/deeper"), &out_of_checkout).unwrap();
        let store = FsStore::with_key_dir(ws.root.clone(), out_of_checkout.join("../keys"));
        assert!(store.lock().unwrap().session().unwrap().is_none());
    }
}

#[test]
fn reinitializing_after_deleting_state_requires_removing_the_enrollment() {
    let ws = Workspace::new();
    ws.init();
    ws.store()
        .lock()
        .unwrap()
        .commit(publish("first"), vec![staged("first")])
        .unwrap();
    let local = ws.store().transaction().unwrap().local_paths().unwrap();
    fs::remove_dir_all(ws.root.join(".ata")).unwrap();

    let err = ws
        .store()
        .lock()
        .unwrap()
        .initialize(SessionConfig {
            tool: Some("test".into()),
            manifest: None,
            source: None,
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: true,
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidStateFile);
    assert!(err.message.contains(&local.enrollment), "{}", err.message);
    assert!(
        !err.message.contains(&*ws.keys.to_string_lossy()),
        "{}",
        err.message
    );

    // The named enrollment is the documented recovery step: its entries share one name.
    for dir in ["", ".heads", ".sessions", ".private"] {
        let entry = ws.keys.join(dir).join(&local.enrollment);
        if entry.is_dir() {
            fs::remove_dir_all(entry).unwrap();
        } else if entry.exists() {
            fs::remove_file(entry).unwrap();
        }
    }
    ws.init();
    let mut tx = ws.store().transaction().unwrap();
    assert!(tx.history().unwrap().recovery.is_none());
    tx.commit(publish("again"), vec![staged("again")]).unwrap();
}

#[test]
fn altered_or_removed_session_cannot_bypass_enrollment_pin() {
    let ws = Workspace::new();
    let mut session = ws.init();
    let mut tx = ws.store().transaction().unwrap();
    tx.commit(publish("first"), vec![staged("first")]).unwrap();
    drop(tx);

    // Changing project_id (or any session field) must fail against the checkout-bound session pin.
    let original_bytes = fs::read(ws.path("session.json")).unwrap();
    session.project_id = "0".repeat(32);
    fs::write(ws.path("session.json"), session.to_canonical()).unwrap();
    assert_eq!(
        ws.store().lock().unwrap().session().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        ws.store().lock().unwrap().history().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );

    // Removing session.json must not allow re-initialization or bypass the existing pin.
    fs::remove_file(ws.path("session.json")).unwrap();
    assert_eq!(
        ws.store().lock().unwrap().session().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        ws.store()
            .lock()
            .unwrap()
            .initialize(SessionConfig {
                tool: Some("test".into()),
                manifest: None,
                source: None,
                target: "target".into(),
                workspace: "migrated".into(),
                snapshot: true,
            })
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );

    // Restoring the exact pinned session restores valid access.
    fs::write(ws.path("session.json"), original_bytes).unwrap();
    assert!(ws.store().lock().unwrap().history().unwrap().trusts(1));
}

#[test]
fn recovery_on_a_copied_checkout_pins_the_recovered_session() {
    let ws = Workspace::new();
    ws.init();
    ws.store()
        .lock()
        .unwrap()
        .commit(publish("first"), vec![staged("first")])
        .unwrap();

    let copy_root = ws.temp.join("recovered-copy");
    let copy_state = copy_root.join(".ata");
    fs::create_dir_all(&copy_state).unwrap();
    for name in ["session.json", "log.jsonl"] {
        fs::copy(ws.path(name), copy_state.join(name)).unwrap();
    }
    let copy = FsStore::with_key_dir(copy_root, ws.keys.clone());
    let mut tx = copy.lock().unwrap();
    assert_eq!(
        tx.history().unwrap().recovery,
        Some(RecoveryReason::UnknownKey)
    );
    tx.recover(AT.into()).unwrap();
    drop(tx);

    // Tampering with session.json after recovery must now fail against the pinned digest.
    let mut tampered = copy.lock().unwrap().session().unwrap().unwrap();
    tampered.workspace = "other-migrated".into();
    fs::write(copy_state.join("session.json"), tampered.to_canonical()).unwrap();
    assert_eq!(
        copy.lock().unwrap().session().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn peek_session_reads_without_creating_state_directory_or_lock() {
    let ws = Workspace::new();
    let store = ws.store();
    assert!(store.peek_session().unwrap().is_none());
    assert!(!ws.root.join(".ata").exists());

    let inside = FsStore::with_key_dir(ws.root.clone(), ws.root.join("keys"));
    assert_eq!(
        inside.peek_session().unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    assert!(!ws.root.join(".ata").exists());

    let session = ws.init();
    assert_eq!(store.peek_session().unwrap(), Some(session));

    fs::remove_dir_all(ws.root.join(".ata")).unwrap();
    assert_eq!(
        store.peek_session().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert!(!ws.root.join(".ata").exists());
}

#[test]
fn private_artifacts_persist_outside_checkout_and_reject_invalid_keys() {
    let ws = Workspace::new();
    ws.init();
    let store = ws.store();
    let mut tx = store.transaction().unwrap();
    let local = tx.local_paths().unwrap();

    // Missing key returns None before the private directory even exists.
    assert_eq!(tx.get_private("hidden.unit1".into()).unwrap(), None);

    // Random bytes produce requested lengths.
    let r1 = tx.random_bytes(32).unwrap();
    let r2 = tx.random_bytes(32).unwrap();
    assert_eq!(r1.len(), 32);
    assert_eq!(r2.len(), 32);
    assert_ne!(r1, r2);
    assert!(tx.random_bytes(0).unwrap().is_empty());

    // Store private artifact and verify it lives outside .ata/ and never inside .ata/ or .ata/objects/.
    let payload = r#"{"secret":"hidden-seed"}"#;
    tx.put_private("hidden.unit_1".into(), payload.into())
        .unwrap();
    assert_eq!(
        tx.get_private("hidden.unit_1".into()).unwrap().as_deref(),
        Some(payload)
    );
    drop(tx);

    // Persists across transactions and lives under local.private (outside the checkout).
    let tx2 = store.lock().unwrap();
    assert_eq!(
        tx2.get_private("hidden.unit_1".into()).unwrap().as_deref(),
        Some(payload)
    );
    let stored_path = local.private.join("hidden.unit_1");
    assert!(stored_path.is_file());
    assert!(!stored_path.starts_with(&ws.root));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&local.private).unwrap().permissions().mode() & 0o077,
            0
        );
        assert_eq!(
            fs::metadata(&stored_path).unwrap().permissions().mode() & 0o077,
            0
        );
    }

    // Nothing under .ata/ or .ata/objects/ contains the private artifact or its key.
    assert!(!ws.path("hidden.unit_1").exists());
    assert!(!ws.path("private").exists());
    assert!(!ws.path("objects").exists());

    // Invalid keys (empty, traversal, slashes, uppercase, leading punctuation, whitespace) are rejected.
    let mut tx3 = tx2;
    for bad in [
        "",
        ".",
        "..",
        "../secret",
        "a/b",
        "a\\b",
        ".hidden",
        "-leading",
        "_leading",
        "Upper",
        "with space",
        "newline\n",
    ] {
        assert_eq!(
            tx3.put_private(bad.into(), "x".into()).unwrap_err().code,
            ErrorCode::InvalidRequest,
            "put_private accepted {bad:?}"
        );
        assert_eq!(
            tx3.get_private(bad.into()).unwrap_err().code,
            ErrorCode::InvalidRequest,
            "get_private accepted {bad:?}"
        );
    }
}

#[test]
fn binary_objects_roundtrip_and_detect_tampering() {
    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().transaction().unwrap();
    let payload: Vec<u8> = vec![0x00, 0xff, 0xfe, 0x80, 0x7f, b'a', b't', b'a'];
    let expected = digest(&payload);
    let event = Event::Snapshot(ata_types::state::SnapshotEvent {
        at: AT.into(),
        snapshot_digest: expected.clone(),
        replaces: None,
    });
    tx.commit(
        event,
        vec![StagedObject::bytes(expected.clone(), payload.clone())],
    )
    .unwrap();
    assert_eq!(
        tx.object_bytes(expected.clone()).unwrap().as_deref(),
        Some(payload.as_slice())
    );
    assert_eq!(
        tx.object(expected.clone()).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    let path = ws.path(&format!("objects/{}", &expected[7..]));
    fs::write(&path, [0x01, 0x02]).unwrap();
    assert_eq!(
        tx.object_bytes(expected).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn authority_dir_enrollment_is_path_independent_and_preserves_trust_and_private_data() {
    let ws = Workspace::new();
    let authority = ws.temp.join("authority");
    let path_a = ws.temp.join("checkout-a");
    let path_b = ws.temp.join("nested/elsewhere/checkout-b");
    fs::create_dir_all(&path_a).unwrap();
    fs::create_dir_all(&path_b).unwrap();

    let store_a = FsStore::with_authority_dir(path_a.clone(), authority.clone());
    assert!(store_a.peek_session().unwrap().is_none());
    {
        let mut tx = store_a.lock().unwrap();
        assert_eq!(tx.get_private("hidden.unit1".into()).unwrap(), None);
        assert_eq!(
            tx.put_private("hidden.unit1".into(), "secret".into())
                .unwrap_err()
                .code,
            ErrorCode::NoSession
        );
    }

    let session = store_a
        .lock()
        .unwrap()
        .initialize(SessionConfig {
            tool: Some("test".into()),
            manifest: None,
            source: None,
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: true,
        })
        .unwrap();
    assert_eq!(store_a.peek_session().unwrap(), Some(session.clone()));

    let first_line = {
        let mut tx = store_a.transaction().unwrap();
        let local = tx.local_paths().unwrap();
        assert_eq!(local.enrollment, session.project_id);
        let line = tx.commit(publish("first"), vec![staged("first")]).unwrap();
        tx.put_private("hidden.unit1".into(), "secret-payload".into())
            .unwrap();
        line
    };

    // Copy .ata/ (session, log, objects) to a completely different path B.
    let src_ata = path_a.join(".ata");
    let dst_ata = path_b.join(".ata");
    fs::create_dir_all(dst_ata.join("objects")).unwrap();
    for name in ["session.json", "log.jsonl"] {
        fs::copy(src_ata.join(name), dst_ata.join(name)).unwrap();
    }
    for entry in fs::read_dir(src_ata.join("objects")).unwrap() {
        let entry = entry.unwrap();
        fs::copy(
            entry.path(),
            dst_ata.join("objects").join(entry.file_name()),
        )
        .unwrap();
    }

    let store_b = FsStore::with_authority_dir(path_b, authority.clone());
    assert_eq!(store_b.peek_session().unwrap(), Some(session.clone()));

    let mut tx_b = store_b.transaction().unwrap();
    let history = tx_b.history().unwrap();
    assert_eq!(history.recovery, None);
    assert!(history.trusts(1));
    assert_eq!(history.events, vec![first_line]);
    assert_eq!(
        tx_b.object(digest("first")).unwrap().as_deref(),
        Some("first")
    );
    assert_eq!(
        tx_b.get_private("hidden.unit1".into()).unwrap().as_deref(),
        Some("secret-payload")
    );

    let second_line = tx_b
        .commit(publish("second"), vec![staged("second")])
        .unwrap();
    let local_b = tx_b.local_paths().unwrap();
    assert_eq!(local_b.enrollment, session.project_id);
    assert_eq!(
        fs::read_to_string(&local_b.head).unwrap(),
        second_line.head().to_canonical()
    );
    assert!(tx_b.history().unwrap().trusts(2));
}

#[test]
fn authority_dir_rejects_tampered_session_with_same_project_id() {
    let ws = Workspace::new();
    let authority = ws.temp.join("authority");
    let store = FsStore::with_authority_dir(ws.root.clone(), authority);

    let mut session = store
        .lock()
        .unwrap()
        .initialize(SessionConfig {
            tool: Some("test".into()),
            manifest: None,
            source: None,
            target: "target".into(),
            workspace: "migrated".into(),
            snapshot: true,
        })
        .unwrap();
    store
        .lock()
        .unwrap()
        .commit(publish("first"), vec![staged("first")])
        .unwrap();

    // Keep the same project_id but modify another field in .ata/session.json.
    session.workspace = "tampered-workspace".into();
    fs::write(ws.path("session.json"), session.to_canonical()).unwrap();

    assert_eq!(
        store.peek_session().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        store.lock().unwrap().session().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        store.lock().unwrap().history().unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        store
            .lock()
            .unwrap()
            .get_private("hidden.unit1".into())
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        store
            .lock()
            .unwrap()
            .put_private("hidden.unit1".into(), "x".into())
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn authority_dir_must_be_outside_the_checkout() {
    let ws = Workspace::new();
    let cases = [
        ws.root.clone(),
        ws.root.join(".ata/authority"),
        ws.root.join("nested/authority"),
        ws.temp.join("outside/../project/authority"),
    ];
    for inside in cases {
        let store = FsStore::with_authority_dir(ws.root.clone(), inside.clone());
        assert_eq!(
            store.peek_session().unwrap_err().code,
            ErrorCode::InvalidRequest,
            "peek_session allowed authority inside checkout: {}",
            inside.display()
        );
        assert_eq!(
            store.lock().unwrap().session().unwrap_err().code,
            ErrorCode::InvalidRequest,
            "session allowed authority inside checkout: {}",
            inside.display()
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = ws.temp.join("authority-dir-link");
        symlink(&ws.root, &link).unwrap();
        let store = FsStore::with_authority_dir(ws.root.clone(), link.join("authority"));
        assert_eq!(
            store.peek_session().unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            store.lock().unwrap().session().unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }
}
