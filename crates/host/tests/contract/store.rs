//! Contract of `ata_host::store::FsStore` through the `Store` and `StoreTransaction` traits:
//! initialization, authority placement, enrollment pins, and tamper detection.

use std::fs;
use std::path::PathBuf;

use ata_host::store::FsStore;
use ata_types::api::ErrorCode;
use ata_types::json::digest;
use ata_types::state::{
    Event, RecordEntry, RecordEvent, RecoveryReason, Session, SessionConfig, SnapshotEvent,
    StagedObject, Store,
};

const AT: &str = "2026-12-04T12:00:00Z";

struct Workspace {
    _guard: tempfile::TempDir,
    temp: PathBuf,
    root: PathBuf,
    keys: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let guard = tempfile::tempdir().unwrap();
        let temp = guard.path().to_path_buf();
        let root = temp.join("project");
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            keys: temp.join("keys"),
            temp,
            _guard: guard,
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
                manifest_name: Some("test".into()),
                manifest: None,
                source: None,
                target: "target".into(),
                workspace: "migrated".into(),
                snapshot: true,
            })
            .unwrap()
    }
}

/// Staged object whose digest matches `text`.
fn staged(text: &str) -> StagedObject {
    StagedObject::text(digest(text), text.into())
}

/// One baseline publication whose object is `text`.
fn publish(text: &str) -> Event {
    Event::Record(RecordEvent {
        at: AT.into(),
        baselines: vec![RecordEntry {
            unit: "u".into(),
            source: None,
            baseline_digest: digest(text),
            approval: None,
            extends: None,
            added: None,
        }],
    })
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
fn working_files_are_replaced_and_ignored_by_git() {
    let ws = Workspace::new();
    ws.init();
    let store = ws.store();
    assert_eq!(store.read_work("a.json").unwrap(), None);
    store.write_work("a.json", "one").unwrap();
    store.write_work("a.json", "two").unwrap();
    assert_eq!(store.read_work("a.json").unwrap().as_deref(), Some("two"));
    assert_eq!(fs::read_dir(ws.path("work")).unwrap().count(), 1);
    let ignored = fs::read_to_string(ws.path(".gitignore")).unwrap();
    assert!(ignored.lines().any(|line| line == "/work/"), "{ignored}");
    // They are no part of the history.
    assert!(store.lock().unwrap().history().unwrap().events.is_empty());
}

#[test]
fn publishing_repairs_a_damaged_object() {
    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().lock().unwrap();
    let text = "canonical object";
    let expected = digest(text);
    tx.commit(publish(text), vec![staged(text)]).unwrap();
    let path = ws.path(&format!("objects/{}", &expected[7..]));
    fs::write(&path, "tampered").unwrap();
    assert_eq!(
        tx.object(expected.clone()).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    tx.commit(publish(text), vec![staged(text)]).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), text);
    assert_eq!(tx.object(expected).unwrap().as_deref(), Some(text));

    // A staged object whose digest disagrees with its contents is rejected as an invalid request.
    let mismatched = StagedObject::text(digest("other"), "actual".into());
    assert_eq!(
        tx.commit(publish("other"), vec![mismatched])
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
}

#[cfg(unix)]
#[test]
fn publishing_leaves_a_correct_object_untouched() {
    use std::os::unix::fs::MetadataExt as _;

    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().lock().unwrap();
    tx.commit(publish("object"), vec![staged("object")])
        .unwrap();
    let path = ws.path(&format!("objects/{}", &digest("object")[7..]));
    // A replacement is a rename of a new file, so it cannot keep the inode.
    let inode = fs::metadata(&path).unwrap().ino();
    tx.commit(publish("object"), vec![staged("object")])
        .unwrap();
    assert_eq!(fs::metadata(path).unwrap().ino(), inode);
}

#[cfg(unix)]
#[test]
fn publishing_refuses_a_symlink_at_the_object_address() {
    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().lock().unwrap();
    tx.commit(publish("first"), vec![staged("first")]).unwrap();
    let outside = ws.temp.join("outside");
    fs::write(&outside, "untouched").unwrap();
    let path = ws.path(&format!("objects/{}", &digest("object")[7..]));
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    assert_eq!(
        tx.commit(publish("object"), vec![staged("object")])
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
    assert!(fs::symlink_metadata(path).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");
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
fn altered_or_removed_session_cannot_bypass_enrollment_pin() {
    let ws = Workspace::new();
    let mut session = ws.init();
    let mut tx = ws.store().lock().unwrap();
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
                manifest_name: Some("test".into()),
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
fn binary_objects_roundtrip_and_detect_tampering() {
    let ws = Workspace::new();
    ws.init();
    let mut tx = ws.store().lock().unwrap();
    let payload: Vec<u8> = vec![0x00, 0xff, 0xfe, 0x80, 0x7f, b'a', b't', b'a'];
    let expected = digest(&payload);
    let event = Event::Snapshot(SnapshotEvent {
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
fn authority_dir_rejects_tampered_session_with_same_project_id() {
    let ws = Workspace::new();
    let authority = ws.temp.join("authority");
    let store = FsStore::with_authority_dir(ws.root.clone(), authority);

    let mut session = store
        .lock()
        .unwrap()
        .initialize(SessionConfig {
            manifest_name: Some("test".into()),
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

#[test]
fn lines_added_at_the_same_time_stay_whole() {
    let ws = Workspace::new();
    let store = ws.store();
    store.append_work("tools.jsonl", "first\n").unwrap();
    // Long enough to take several writes each.
    let line = |letter: u8| format!("{}\n", char::from(letter).to_string().repeat(1 << 20));
    std::thread::scope(|scope| {
        for letter in b'a'..=b'h' {
            let (ws, line) = (&ws, line(letter));
            scope.spawn(move || {
                for _ in 0..4 {
                    ws.store().append_work("tools.jsonl", &line).unwrap();
                }
            });
        }
    });
    let text = store.read_work("tools.jsonl").unwrap().unwrap();
    let mut lines: Vec<_> = text.split_inclusive('\n').collect();
    assert_eq!(lines.remove(0), "first\n");
    lines.sort_unstable();
    let expected: Vec<_> = (b'a'..=b'h')
        .flat_map(|letter| std::iter::repeat_n(line(letter), 4))
        .collect();
    assert!(lines == expected, "a line is torn or lost");
}

#[test]
fn a_working_file_that_is_no_file_takes_no_line() {
    let ws = Workspace::new();
    fs::create_dir_all(ws.path("work/tools.jsonl")).unwrap();
    assert!(ws.store().append_work("tools.jsonl", "line\n").is_err());
}
