use super::*;
use ata_types::state::{RecordEntry, RecordEvent};

const UNIT: &str = "../../unit/f";
const AT: &str = "2026-12-04T12:00:00Z";

struct Workspace {
    temp: PathBuf,
    root: PathBuf,
    keys: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let temp = env::temp_dir().join(format!("ata-store-test-{}", random_id().unwrap()));
        fs::create_dir(&temp).unwrap();
        Self {
            root: temp.join("repo"),
            keys: temp.join("keys"),
            temp,
        }
    }

    fn store(&self) -> FsStore {
        FsStore::with_key_dir(self.root.clone(), self.keys.clone())
    }

    fn state(&self, file: &str) -> PathBuf {
        self.root.join(".ata").join(file)
    }

    fn trace_path(&self) -> PathBuf {
        self.state(&format!("traces/{}.jsonl", &digest(UNIT)[7..39]))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.temp).unwrap();
    }
}

fn role(id: &str) -> RoleBinding {
    RoleBinding {
        plugin: "test".into(),
        role: id.into(),
    }
}

fn record(text: &str) -> AuditEvent {
    AuditEvent::Record(RecordEvent {
        at: AT.into(),
        traces: vec![RecordEntry {
            unit: UNIT.into(),
            trace_hash: digest(text),
        }],
    })
}

#[test]
fn locking_is_exclusive_and_session_identity_and_key_survive_reopening() {
    let ws = Workspace::new();
    let store = ws.store();
    let mut tx = store.lock().unwrap();
    assert!(tx.session().unwrap().is_none());
    let session = tx
        .initialize(role("source"), role("target"), "out/port".into())
        .unwrap();
    let key_path = ws.keys.join(&session.repo_id);
    let key = fs::read(&key_path).unwrap();
    assert_eq!(key.len(), 32);
    assert!(!key_path.starts_with(&ws.root));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(key_path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    let contender = ws.store();
    match contender.lock() {
        Err(err) => assert_eq!(err.code, ErrorCode::Locked),
        Ok(_) => panic!("independent handle entered the locked repository"),
    }
    drop(tx);
    let tx = contender.lock().unwrap();
    assert_eq!(tx.session().unwrap(), Some(session.clone()));
    assert!(tx.verification_key(session.repo_id).unwrap().is_some());
    assert_eq!(fs::read(key_path).unwrap(), key);
}

#[test]
fn interrupted_replacement_with_a_torn_audit_line_restores_the_committed_baseline() {
    let ws = Workspace::new();
    let store = ws.store();
    let mut tx = store.lock().unwrap();
    let old = "old contents\n";
    let new = "new contents\n";
    let old_event = record(old);
    let new_event = record(new);
    tx.commit(old_event.clone(), vec![old.into()]).unwrap();
    assert_eq!(fs::read_to_string(ws.trace_path()).unwrap(), old);
    drop(tx);

    // Persist the same durable information the writer leaves after installing a replacement
    // but before its log append finishes; the original log prefix must remain byte-identical.
    let audit = ws.state("audit.jsonl");
    let offset = audit.metadata().unwrap().len();
    let pending = ws.state(".pending");
    fs::create_dir(&pending).unwrap();
    fs::write(pending.join("0"), old).unwrap();
    let line = format!("{}\n", new_event.to_canonical());
    fs::write(pending.join("commit"), format!("{offset}\n{line}")).unwrap();
    fs::write(ws.trace_path(), new).unwrap();
    OpenOptions::new()
        .append(true)
        .open(&audit)
        .unwrap()
        .write_all(&line.as_bytes()[..20])
        .unwrap();

    let tx = ws.store().lock().unwrap();
    assert_eq!(
        tx.artifact(Artifact::Trace(UNIT.into()))
            .unwrap()
            .as_deref(),
        Some(old)
    );
    assert_eq!(tx.audit().unwrap(), [old_event]);
    assert_eq!(audit.metadata().unwrap().len(), offset);
    assert!(!pending.exists());
}

#[test]
fn recovery_retains_a_replacement_when_its_audit_append_finished() {
    let ws = Workspace::new();
    let store = ws.store();
    let mut tx = store.lock().unwrap();
    let old = "old contents\n";
    let new = "new contents\n";
    let old_event = record(old);
    let new_event = record(new);
    tx.commit(old_event.clone(), vec![old.into()]).unwrap();
    let audit = ws.state("audit.jsonl");
    let offset = audit.metadata().unwrap().len();
    tx.commit(new_event.clone(), vec![new.into()]).unwrap();
    drop(tx);

    let pending = ws.state(".pending");
    fs::create_dir(&pending).unwrap();
    fs::write(pending.join("0"), old).unwrap();
    fs::write(
        pending.join("commit"),
        format!("{offset}\n{}\n", new_event.to_canonical()),
    )
    .unwrap();
    let tx = ws.store().lock().unwrap();
    assert_eq!(
        tx.artifact(Artifact::Trace(UNIT.into()))
            .unwrap()
            .as_deref(),
        Some(new)
    );
    assert_eq!(tx.audit().unwrap(), [old_event, new_event]);
    assert!(!pending.exists());
}

#[test]
fn present_but_uncommitted_trace_is_not_in_the_audit_log() {
    let ws = Workspace::new();
    let store = ws.store();
    let tx = store.lock().unwrap();
    let text = "abandoned trace\n";
    let pending = ws.state(".pending");
    fs::create_dir(&pending).unwrap();
    fs::write(
        pending.join("commit"),
        format!("0\n{}\n", record(text).to_canonical()),
    )
    .unwrap();
    fs::create_dir(ws.state("traces")).unwrap();
    fs::write(ws.trace_path(), text).unwrap();
    drop(tx);
    let tx = ws.store().lock().unwrap();
    assert!(tx.audit().unwrap().is_empty());
    assert!(tx.artifact(Artifact::Trace(UNIT.into())).unwrap().is_none());
}

#[test]
fn log_rejects_duplicate_members() {
    let ws = Workspace::new();
    let tx = ws.store().lock().unwrap();
    let input = record("artifact")
        .to_canonical()
        .replace("\"event\":", "\"event\":\"record\",\"event\":");
    fs::write(ws.state("audit.jsonl"), format!("{input}\n")).unwrap();
    assert_eq!(tx.audit().unwrap_err().code, ErrorCode::InvalidStateFile);
}

#[cfg(unix)]
#[test]
fn a_recovery_backup_cannot_import_files_from_outside_the_repository() {
    let ws = Workspace::new();
    let mut tx = ws.store().lock().unwrap();
    let session = tx
        .initialize(role("source"), role("target"), "out".into())
        .unwrap();
    let pending = ws.state(".pending");
    let text = "abandoned trace\n";
    fs::create_dir(&pending).unwrap();
    fs::write(
        pending.join("commit"),
        format!("0\n{}\n", record(text).to_canonical()),
    )
    .unwrap();
    std::os::unix::fs::symlink(ws.keys.join(session.repo_id), pending.join("0")).unwrap();
    fs::create_dir(ws.state("traces")).unwrap();
    fs::write(ws.trace_path(), text).unwrap();
    drop(tx);
    match ws.store().lock() {
        Err(err) => assert_eq!(err.code, ErrorCode::InvalidStateFile),
        Ok(_) => panic!("symlinked backup was accepted"),
    }
    assert_eq!(fs::read_to_string(ws.trace_path()).unwrap(), text);
}
