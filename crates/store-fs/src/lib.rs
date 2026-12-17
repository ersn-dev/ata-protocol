//! Durable immutable objects, signed history, and local enrollment for project state.

use std::fs::{self, OpenOptions};
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ata_types::api::{ApiError, ErrorCode};
use ata_types::json::digest;
use ata_types::state::{
    Event, Head, History, LogEvent, RecoveryEvent, RecoveryReason, SESSION_SCHEMA, Session,
    SessionConfig, SigningKey, StagedObject, Store, StoreTransaction,
};

mod authority;
mod files;
mod lock;

use authority::{
    enroll, pin_head, pin_session, read_key, read_session_pin, read_verified_session_for,
    resolve_authority_dirs,
};
use files::{
    atomic_write, ensure_directory, random_hex, read_bytes, read_log, read_string, state_path,
    sync_dir, temporary_file,
};
#[cfg(test)]
use lock::Boundary;
use lock::ProjectLock;

fn locked() -> ApiError {
    error(ErrorCode::Locked, "project is locked")
}

/// How the local authority directory and enrollment scope are resolved.
#[derive(Clone)]
enum Authority {
    /// `$XDG_DATA_HOME/ata` (or `~/.local/share/ata`), keyed by `digest(canonical_root)`.
    DefaultXdg,
    /// Custom directory, keyed by `digest(canonical_root)`.
    KeyDir(PathBuf),
    /// Custom directory, keyed by `session.project_id` (path-independent).
    ByProject(PathBuf),
}

/// Filesystem implementation of the state store for one project root.
pub struct FsStore {
    root: PathBuf,
    authority: Authority,
}

impl FsStore {
    /// Use the project root and the user's XDG data directory.
    ///
    /// The local authority lives in `$XDG_DATA_HOME/ata` (by default `~/.local/share/ata`).
    /// Its `keys/`, `heads/`, `sessions/` and `private/` directories hold one entry per enrolled
    /// checkout, named by its enrollment ID: the hex SHA-256 of the canonical checkout path.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            authority: Authority::DefaultXdg,
        }
    }

    /// Override the private key directory. Pins live under `.heads` in that directory,
    /// keyed by the canonical checkout path.
    pub fn with_key_dir(root: PathBuf, key_dir: PathBuf) -> Self {
        Self {
            root,
            authority: Authority::KeyDir(key_dir),
        }
    }

    /// Use an explicit authority directory whose entries are keyed by `session.project_id`
    /// rather than the canonical checkout path.
    ///
    /// Keys live directly under `authority_dir`, with `.heads`, `.sessions`, and `.private`
    /// subdirectories matching [`FsStore::with_key_dir`].
    pub fn with_authority_dir(root: PathBuf, authority_dir: PathBuf) -> Self {
        Self {
            root,
            authority: Authority::ByProject(authority_dir),
        }
    }

    fn transaction(&self) -> Result<Transaction, ApiError> {
        let root = self
            .root
            .canonicalize()
            .map_err(|err| io_error(&self.root, err))?;
        let dir = root.join(".ata");
        ensure_directory(&dir, false)?;
        let path = dir.join("lock");
        state_path(&path, false)?;
        let lock = ProjectLock::acquire(&path)?;
        Ok(Transaction {
            dir,
            canonical_root: root,
            authority: self.authority.clone(),
            snapshot: None,
            _lock: lock,
            #[cfg(test)]
            crash: None,
        })
    }
}

impl Store for FsStore {
    fn peek_session(&self) -> Result<Option<Session>, ApiError> {
        let root = self
            .root
            .canonicalize()
            .map_err(|err| io_error(&self.root, err))?;
        read_verified_session_for(&root, &root.join(".ata"), &self.authority)
    }

    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError> {
        Ok(Box::new(self.transaction()?))
    }
}

struct Transaction {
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

struct LocalPaths {
    enrollment: String,
    key: PathBuf,
    head: PathBuf,
    session: PathBuf,
    private: PathBuf,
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

struct ByProjects {
    keys: PathBuf,
    heads: PathBuf,
    sessions: PathBuf,
    private_root: PathBuf,
}

impl ByProjects {
    fn scoped(&self, scope: &str) -> LocalPaths {
        LocalPaths {
            key: self.keys.join(scope),
            head: self.heads.join(scope),
            session: self.sessions.join(scope),
            private: self.private_root.join(scope),
            enrollment: scope.to_owned(),
        }
    }
}

fn validate_private_key(key: &str) -> Result<(), ApiError> {
    if !ata_types::scenario::is_name(key) {
        return Err(error(
            ErrorCode::InvalidRequest,
            format!("invalid private artifact key {key:?}"),
        ));
    }
    Ok(())
}

fn root_scope(canonical_root: &Path) -> String {
    let path_hash = digest(canonical_root.as_os_str().as_encoded_bytes());
    path_hash[7..].to_owned()
}

fn verify_session_against_local(
    path: &Path,
    session: Option<Session>,
    local: &LocalPaths,
) -> Result<Option<Session>, ApiError> {
    let pinned_session = read_session_pin(&local.session)?;
    match (&session, pinned_session) {
        (Some(session), Some(expected)) => {
            if digest(session.to_canonical()) != expected {
                return Err(invalid_at(
                    path,
                    "session digest does not match local enrollment pin",
                ));
            }
        }
        (None, Some(_)) => return Err(missing_session(path, local)),
        (None, None) => {
            if read_bytes(&local.key)?.is_some() || read_bytes(&local.head)?.is_some() {
                return Err(missing_session(path, local));
            }
        }
        (Some(_), None) => {}
    }
    Ok(session)
}

/// The checkout is enrolled but its session is gone: deleting `.ata/` never starts over silently.
fn missing_session(path: &Path, local: &LocalPaths) -> ApiError {
    invalid_at(
        path,
        &format!(
            "session metadata is missing for enrolled checkout {}; restore .ata/ (for example \
             from version control), or delete this enrollment from the local authority \
             directory to start a new session here",
            local.enrollment
        ),
    )
}

fn error(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
    }
}
fn io_error(path: &Path, err: io::Error) -> ApiError {
    error(
        ErrorCode::StorageFailure,
        format!("{}: {err}", path.display()),
    )
}
fn invalid_at(path: &Path, what: &str) -> ApiError {
    error(
        ErrorCode::InvalidStateFile,
        format!("{}: {what}", path.display()),
    )
}

fn parse_at<T: FromStr<Err = ApiError>>(path: &Path, text: &str) -> Result<T, ApiError> {
    text.parse()
        .map_err(|err: ApiError| invalid_at(path, &err.message))
}
fn entropy(bytes: &mut [u8]) -> Result<(), ApiError> {
    getrandom::fill(bytes)
        .map_err(|err| error(ErrorCode::StorageFailure, format!("OS randomness: {err}")))
}

#[cfg(test)]
mod tests;
