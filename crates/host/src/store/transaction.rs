//! One locked store transaction: objects, the signed log, and local enrollment.
//!
//! - `Transaction`: holds the project lock and implements `StoreTransaction`.
//! - `Snapshot`: history facts cached between `history`, `recover`, and `commit`.
//! - `read_log`: tolerant log reader that reports the length of the complete prefix.
//! - tests (private): crash boundaries, enrollment pins, and private artifacts.

use std::fs::{self, OpenOptions};
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use ata_types::api::{ApiError, ErrorCode};
use ata_types::json::digest;
use ata_types::state::{
    Event, Head, History, LogEvent, RecoveryEvent, RecoveryReason, SESSION_SCHEMA, Session,
    SessionConfig, SigningKey, StagedObject, StoreTransaction,
};

use super::files::{
    atomic_write, ensure_directory, entropy, error, invalid_at, io_error, parse_at, random_hex,
    read_bytes, read_string, state_path, sync_dir, temporary_file,
};
use super::local::{
    Authority, LocalPaths, enroll, pin_head, pin_session, read_key, read_session_pin,
    read_verified_session_for, resolve_authority_dirs, root_scope, validate_private_key,
};
use super::lock::ProjectLock;

pub(super) struct Transaction {
    dir: PathBuf,
    canonical_root: PathBuf,
    authority: Authority,
    snapshot: Option<Snapshot>,
    _lock: ProjectLock,
    #[cfg(test)]
    crash: Option<Boundary>,
}

struct Snapshot {
    local: LocalPaths,
    session_digest: String,
    head: Option<Head>,
    pin: Option<Head>,
    trusted: bool,
    recovery: Option<RecoveryReason>,
    complete_len: u64,
}

impl StoreTransaction for Transaction {
    fn session(&self) -> Result<Option<Session>, ApiError> {
        read_verified_session_for(&self.canonical_root, &self.dir, &self.authority)
    }

    fn initialize(&mut self, config: SessionConfig) -> Result<Session, ApiError> {
        if self.session()?.is_some() {
            return Err(error(
                ErrorCode::AlreadyInitialized,
                "session already exists",
            ));
        }
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            project_id: random_hex::<16>()?,
            tool: config.tool,
            manifest: config.manifest,
            source: config.source,
            target: config.target,
            workspace: config.workspace,
            snapshot: Some(config.snapshot),
        };
        let text = session.to_canonical();
        text.parse::<Session>()
            .map_err(|err| error(ErrorCode::InvalidRequest, err.message))?;
        let local = self.local_paths_for_session(&session)?;
        if read_bytes(&self.dir.join("log.jsonl"))?.is_some_and(|bytes| !bytes.is_empty()) {
            return Err(error(
                ErrorCode::InvalidStateFile,
                "history exists without a session",
            ));
        }
        if read_bytes(&local.key)?.is_some()
            || read_bytes(&local.head)?.is_some()
            || read_bytes(&local.session)?.is_some()
        {
            return Err(error(
                ErrorCode::InvalidStateFile,
                format!(
                    "local authority enrollment {} already exists",
                    local.enrollment
                ),
            ));
        }
        enroll(&local.key)?;
        pin_session(&local.session, &digest(&text))?;
        atomic_write(
            &self.dir.join(".gitignore"),
            b"/lock\n/.write-*\n/objects/.write-*\n",
            false,
        )?;
        // Stored text is hashed as bytes: a checkout must never convert its line endings.
        atomic_write(&self.dir.join(".gitattributes"), b"* -text\n", false)?;
        atomic_write(&self.dir.join("session.json"), text.as_bytes(), false)?;
        Ok(session)
    }

    fn object(&self, expected: String) -> Result<Option<String>, ApiError> {
        let path = self.object_path(&expected)?;
        let Some(bytes) = self.object_bytes(expected)? else {
            return Ok(None);
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|err| invalid_at(&path, &err.to_string()))
    }

    fn object_bytes(&self, expected: String) -> Result<Option<Vec<u8>>, ApiError> {
        let path = self.object_path(&expected)?;
        let contents = read_bytes(&path)?;
        if contents
            .as_ref()
            .is_some_and(|bytes| digest(bytes) != expected)
        {
            return Err(invalid_at(
                &path,
                "immutable object digest does not match its name",
            ));
        }
        Ok(contents)
    }

    fn history(&mut self) -> Result<History, ApiError> {
        let session = self
            .session()?
            .ok_or_else(|| error(ErrorCode::NoSession, "initialize a session first"))?;
        let session_digest = digest(session.to_canonical());
        let local = self.local_paths_for_session(&session)?;
        let original_pin: Option<Head> = read_string(&local.head)?
            .map(|text| parse_at(&local.head, &text))
            .transpose()?;
        let key = read_key(&local.key)?;
        let (events, complete_len) = read_log(&self.dir.join("log.jsonl"))?;
        let history = History::verify(events, key.as_ref(), original_pin.clone())?;
        let head = history.head();
        let mut pin = original_pin;
        if history.trusted_from.is_some() && head != pin {
            let latest = head
                .as_ref()
                .expect("an authenticated empty log never replaces a pin");
            pin_head(&local.head, latest)?;
            pin.clone_from(&head);
        }
        self.snapshot = Some(Snapshot {
            local,
            session_digest,
            head,
            pin,
            trusted: history.trusted_from.is_some(),
            recovery: history.recovery,
            complete_len,
        });
        Ok(history)
    }

    fn recover(&mut self, at: String) -> Result<(), ApiError> {
        let snapshot = self.take_snapshot()?;
        if snapshot.trusted {
            self.snapshot = Some(snapshot);
            return Ok(());
        }
        let reason = snapshot
            .recovery
            .expect("untrusted histories have a reason");
        let key = enroll(&snapshot.local.key)?;
        if read_session_pin(&snapshot.local.session)?.is_none() {
            pin_session(&snapshot.local.session, &snapshot.session_digest)?;
        }
        let event = Event::Recover(RecoveryEvent {
            at,
            reason,
            replaces: snapshot.pin.clone(),
        });
        self.append(event, snapshot, &key)?;
        Ok(())
    }

    fn commit(&mut self, event: Event, objects: Vec<StagedObject>) -> Result<LogEvent, ApiError> {
        let snapshot = self.take_snapshot()?;
        if !snapshot.trusted {
            return Err(error(
                ErrorCode::UnauthenticatedHistory,
                "local history must be recovered before committing",
            ));
        }
        if matches!(event, Event::Recover(_)) {
            return Err(error(
                ErrorCode::InvalidRequest,
                "recovery must use the enrolled checkpoint",
            ));
        }
        for object in &objects {
            let valid_digest = object.digest.strip_prefix("sha256:").is_some_and(|hex| {
                hex.len() == 64
                    && hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            });
            if !valid_digest || digest(&object.bytes) != object.digest {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    "staged object digest does not match its contents",
                ));
            }
        }
        let key = read_key(&snapshot.local.key)?.ok_or_else(|| {
            error(
                ErrorCode::UnauthenticatedHistory,
                "local signing key disappeared",
            )
        })?;
        let has_objects = !objects.is_empty();
        for object in objects {
            self.publish_object(object.digest, &object.bytes)?;
        }
        if has_objects {
            // A prior attempt may have stopped after creating the objects directory or
            // renaming an object, but before syncing the corresponding parent.
            sync_dir(&self.dir.join("objects"))?;
            sync_dir(&self.dir)?;
            #[cfg(test)]
            self.checkpoint(Boundary::ObjectDirectorySynced)?;
        }
        self.append(event, snapshot, &key)
    }

    fn random_bytes(&self, len: usize) -> Result<Vec<u8>, ApiError> {
        let mut buf = vec![0u8; len];
        entropy(&mut buf)?;
        Ok(buf)
    }

    fn put_private(&mut self, key: String, content: String) -> Result<(), ApiError> {
        validate_private_key(&key)?;
        let path = self.local_paths()?.private.join(&key);
        state_path(&path, false)?;
        atomic_write(&path, content.as_bytes(), true)
    }

    fn get_private(&self, key: String) -> Result<Option<String>, ApiError> {
        validate_private_key(&key)?;
        let dirs = resolve_authority_dirs(&self.canonical_root, &self.authority)?;
        let local = match &self.authority {
            Authority::DefaultXdg | Authority::KeyDir(_) => {
                dirs.scoped(&root_scope(&self.canonical_root))
            }
            Authority::ByProject(_) => {
                let Some(session) = self.session()? else {
                    return Ok(None);
                };
                dirs.scoped(&session.project_id)
            }
        };
        read_string(&local.private.join(&key))
    }
}

impl Transaction {
    /// Lock the project at `root` and start a transaction bound to `authority`.
    pub(super) fn open(root: &Path, authority: Authority) -> Result<Self, ApiError> {
        let root = root.canonicalize().map_err(|err| io_error(root, err))?;
        let dir = root.join(".ata");
        ensure_directory(&dir, false)?;
        let path = dir.join("lock");
        state_path(&path, false)?;
        let lock = ProjectLock::acquire(&path)?;
        Ok(Self {
            dir,
            canonical_root: root,
            authority,
            snapshot: None,
            _lock: lock,
            #[cfg(test)]
            crash: None,
        })
    }

    fn take_snapshot(&mut self) -> Result<Snapshot, ApiError> {
        if self.snapshot.is_none() {
            self.history()?;
        }
        Ok(self
            .snapshot
            .take()
            .expect("loaded history establishes a snapshot"))
    }

    fn local_paths_for_session(&self, session: &Session) -> Result<LocalPaths, ApiError> {
        let dirs = resolve_authority_dirs(&self.canonical_root, &self.authority)?;
        Ok(match &self.authority {
            Authority::DefaultXdg | Authority::KeyDir(_) => {
                dirs.scoped(&root_scope(&self.canonical_root))
            }
            Authority::ByProject(_) => dirs.scoped(&session.project_id),
        })
    }

    fn local_paths(&self) -> Result<LocalPaths, ApiError> {
        let dirs = resolve_authority_dirs(&self.canonical_root, &self.authority)?;
        match &self.authority {
            Authority::DefaultXdg | Authority::KeyDir(_) => {
                Ok(dirs.scoped(&root_scope(&self.canonical_root)))
            }
            Authority::ByProject(_) => {
                let session = self
                    .session()?
                    .ok_or_else(|| error(ErrorCode::NoSession, "initialize a session first"))?;
                Ok(dirs.scoped(&session.project_id))
            }
        }
    }

    fn object_path(&self, expected: &str) -> Result<PathBuf, ApiError> {
        let name = expected
            .strip_prefix("sha256:")
            .filter(|hex| {
                hex.len() == 64
                    && hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .ok_or_else(|| error(ErrorCode::InvalidStateFile, "invalid object digest"))?;
        Ok(self.dir.join("objects").join(name))
    }

    /// Write an object under its digest name unless it exists; the caller syncs the directory.
    fn publish_object(&mut self, expected: String, bytes: &[u8]) -> Result<(), ApiError> {
        let path = self.object_path(&expected)?;
        if self.object_bytes(expected)?.is_some() {
            return Ok(());
        }
        let dir = path.parent().expect("object directory");
        ensure_directory(dir, false)?;
        let temporary = temporary_file(dir, bytes, false)?;
        #[cfg(test)]
        self.checkpoint(Boundary::ObjectTempSynced)?;
        fs::rename(&temporary, &path).map_err(|err| io_error(&path, err))?;
        #[cfg(test)]
        self.checkpoint(Boundary::ObjectRenamed)?;
        Ok(())
    }

    fn append(
        &mut self,
        event: Event,
        mut snapshot: Snapshot,
        key: &SigningKey,
    ) -> Result<LogEvent, ApiError> {
        let line = LogEvent::new(event, snapshot.head.take(), key)?;
        let mut text = line.to_canonical();
        text.push('\n');
        let path = self.dir.join("log.jsonl");
        state_path(&path, false)?;
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| io_error(&path, err))?;
        let end = file.metadata().map_err(|err| io_error(&path, err))?.len();
        if end < snapshot.complete_len {
            return Err(invalid_at(&path, "log shortened while locked"));
        }
        if end > snapshot.complete_len {
            file.set_len(snapshot.complete_len)
                .map_err(|err| io_error(&path, err))?;
        }
        file.seek(SeekFrom::Start(snapshot.complete_len))
            .map_err(|err| io_error(&path, err))?;
        #[cfg(test)]
        if self.crash == Some(Boundary::LogTorn) {
            file.write_all(&text.as_bytes()[..text.len() / 2])
                .and_then(|()| file.sync_all())
                .map_err(|err| io_error(&path, err))?;
            self.checkpoint(Boundary::LogTorn)?;
        }
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|err| io_error(&path, err))?;
        sync_dir(&self.dir)?;
        #[cfg(test)]
        self.checkpoint(Boundary::LogSynced)?;
        let head = line.head();
        pin_head(&snapshot.local.head, &head)?;
        #[cfg(test)]
        self.checkpoint(Boundary::HeadPinned)?;
        snapshot.complete_len += text.len() as u64;
        snapshot.pin = Some(head.clone());
        snapshot.head = Some(head);
        snapshot.trusted = true;
        self.snapshot = Some(snapshot);
        Ok(line)
    }

    #[cfg(test)]
    fn checkpoint(&self, boundary: Boundary) -> Result<(), ApiError> {
        if self.crash == Some(boundary) {
            Err(error(
                ErrorCode::StorageFailure,
                format!("interrupted after {boundary:?}"),
            ))
        } else {
            Ok(())
        }
    }
}

fn read_log(path: &Path) -> Result<(Vec<LogEvent>, u64), ApiError> {
    let Some(bytes) = read_bytes(path)? else {
        return Ok((Vec::new(), 0));
    };
    let end = bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |pos| pos + 1);
    let text =
        std::str::from_utf8(&bytes[..end]).map_err(|err| invalid_at(path, &err.to_string()))?;
    let events = text
        .split_terminator('\n')
        .enumerate()
        .map(|(index, line)| {
            line.parse().map_err(|err: ApiError| {
                invalid_at(path, &format!("line {}: {}", index + 1, err.message))
            })
        })
        .collect::<Result<_, _>>()?;
    Ok((events, end as u64))
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boundary {
    ObjectTempSynced,
    ObjectRenamed,
    ObjectDirectorySynced,
    LogTorn,
    LogSynced,
    HeadPinned,
}

#[cfg(test)]
mod tests {
    use std::env;

    use ata_types::state::{RecordEntry, RecordEvent, Store};

    use super::super::FsStore;
    use super::*;

    const AT: &str = "2026-12-04T12:00:00Z";

    struct Workspace {
        temp: PathBuf,
        root: PathBuf,
        keys: PathBuf,
    }

    impl Workspace {
        fn new() -> Self {
            let temp =
                env::temp_dir().join(format!("ata-store-test-{}", random_hex::<16>().unwrap()));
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
}
