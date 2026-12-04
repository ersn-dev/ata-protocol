use super::*;
use ata_types::state::{DiscoverEvent, RecordEntry, RecordEvent};

const AT: &str = "2026-12-04T12:00:00Z";

struct Workspace {
    temp: PathBuf,
    root: PathBuf,
    keys: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let temp = env::temp_dir().join(format!("ata-store-test-{}", random_hex::<16>().unwrap()));
        let root = temp.join("repo");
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
        let binding = |id: &str| RoleBinding {
            plugin: "test".into(),
            role: id.into(),
        };
        self.store()
            .lock()
            .unwrap()
            .initialize(binding("source"), binding("target"), "out".into())
            .unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.temp).unwrap();
    }
}

fn discover(text: &str) -> Event {
    Event::Discover(DiscoverEvent {
        at: AT.into(),
        idl_hash: digest(text),
    })
}

fn record(traces: &[(&str, &str)]) -> Event {
    Event::Record(RecordEvent {
        at: AT.into(),
        traces: traces
            .iter()
            .map(|(unit, text)| RecordEntry {
                unit: (*unit).into(),
                trace_hash: digest(text),
                approval: None,
            })
            .collect(),
    })
}

#[test]
fn lock_and_enrolled_authority_are_bound_to_the_canonical_checkout() {
    let ws = Workspace::new();
    let session = ws.init();
    let original = ws.store();
    let mut tx = original.transaction().unwrap();
    let local = tx.local_paths(&session).unwrap();
    assert_eq!(fs::metadata(&local.key).unwrap().len(), 32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&local.key).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let line = tx.commit(discover("idl"), vec!["idl".into()]).unwrap();
    let pinned = fs::read_to_string(&local.head).unwrap();
    assert_eq!(pinned, line.head().to_canonical());
    match ws.store().lock() {
        Err(err) => assert_eq!(err.code, ErrorCode::Locked),
        Ok(_) => panic!("repository lock was not exclusive"),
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
        let session = ws.init();
        let mut tx = ws.store().transaction().unwrap();
        let old = record(&[("a", "old-a"), ("b", "old-b")]);
        let old_line = tx
            .commit(old, vec!["old-a".into(), "old-b".into()])
            .unwrap();
        let new = record(&[("a", "new-a"), ("b", "new-b")]);
        tx.crash = Some(boundary);
        assert_eq!(
            tx.commit(new.clone(), vec!["new-a".into(), "new-b".into()])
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
                .commit(new, vec!["new-a".into(), "new-b".into()])
                .unwrap();
            assert_eq!(
                retried.prev.as_deref(),
                Some(old_line.head().digest.as_str())
            );
        }
        let final_history = restarted.history().unwrap();
        let head_path = restarted.local_paths(&session).unwrap().head;
        assert_eq!(
            fs::read_to_string(head_path).unwrap(),
            final_history.head().unwrap().to_canonical()
        );
        assert!(final_history.trusts(2));
    }
}

#[test]
fn interior_corruption_is_an_error_but_recovery_survives_an_unpinned_append() {
    let ws = Workspace::new();
    let session = ws.init();
    let mut tx = ws.store().transaction().unwrap();
    let first = tx.commit(discover("first"), vec!["first".into()]).unwrap();
    let second = tx
        .commit(discover("second"), vec!["second".into()])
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
        fs::read_to_string(tx.local_paths(&session).unwrap().head).unwrap(),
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
    tx.commit(discover(text), vec![text.into()]).unwrap();
    let path = ws.path(&format!("objects/{}", &expected[7..]));
    fs::write(&path, "tampered").unwrap();
    assert_eq!(
        tx.object(expected).unwrap_err().code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        tx.commit(discover(text), vec![text.into()])
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "tampered");
}
