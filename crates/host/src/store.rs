//! Filesystem state store for one project root: durable immutable objects, a signed append-only
//! history, and local enrollment of the checkout.
//!
//! Sections, in order:
//! - `FsStore`: the public entry point; implements `ata_types::state::Store`.
//! - `Transaction`: one locked transaction (objects, log append, recovery, private artifacts).
//! - Local authority: authority directories, enrollment pins, and the signing key.
//! - `ProjectLock`: the exclusive `.ata/lock` hold.
//! - File primitives: error mapping and crash-safe file operations.
//!
//! Behavior is covered by `tests/contract/store.rs` (public API) and by inline tests (crash
//! boundaries and lock inheritance).

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};

use ata_types::api::{ApiError, ErrorCode};
use ata_types::json::digest;
use ata_types::state::{
    Event, Head, History, LogEvent, RecoveryEvent, RecoveryReason, SESSION_SCHEMA, Session,
    SessionConfig, SigningKey, StagedObject, Store, StoreTransaction,
};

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

    /// Read the working file `name`: a note of the runtime that is neither state nor evidence.
    pub fn read_work(&self, name: &str) -> Result<Option<String>, ApiError> {
        read_string(&self.root.join(".ata/work").join(name))
    }

    /// Replace the working file `name`. Another process sees the old or the new text.
    pub fn write_work(&self, name: &str, text: &str) -> Result<(), ApiError> {
        let path = self.root.join(".ata/work").join(name);
        atomic_write(&path, text.as_bytes(), false)
    }

    /// Add `text`, one or more whole lines, at the end of the working file `name`. What processes
    /// add at the same time does not mix.
    pub fn append_work(&self, name: &str, text: &str) -> Result<(), ApiError> {
        let path = self.root.join(".ata/work").join(name);
        ensure_directory(path.parent().expect("working folder"), false)?;
        state_path(&path, false)?;
        let failed = |err| io_error(&path, err);
        // Windows locks only a handle that can read.
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)
            .map_err(failed)?;
        // Closing the file releases the lock.
        file.lock().map_err(failed)?;
        file.write_all(text.as_bytes()).map_err(failed)
    }

    fn transaction(&self) -> Result<Transaction, ApiError> {
        Transaction::open(&self.root, self.authority.clone())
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
            manifest_name: config.manifest_name,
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
            b"/lock\n/work/\n/.write-*\n/objects/.write-*\n",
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
        let session = self.session()?.ok_or_else(|| {
            error(
                ErrorCode::NoSession,
                "nothing is set up here yet; run `ata start` first",
            )
        })?;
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

    fn store_objects(&mut self, objects: Vec<StagedObject>) -> Result<(), ApiError> {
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
        if objects.is_empty() {
            return Ok(());
        }
        for object in objects {
            self.publish_object(object.digest, &object.bytes)?;
        }
        // A prior attempt may have stopped after creating the objects directory or
        // renaming an object, but before syncing the corresponding parent.
        sync_dir(&self.dir.join("objects"))?;
        sync_dir(&self.dir)?;
        #[cfg(test)]
        self.checkpoint(Boundary::ObjectDirectorySynced)?;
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
        let key = read_key(&snapshot.local.key)?.ok_or_else(|| {
            error(
                ErrorCode::UnauthenticatedHistory,
                "local signing key disappeared",
            )
        })?;
        self.store_objects(objects)?;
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
    fn open(root: &Path, authority: Authority) -> Result<Self, ApiError> {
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
                let session = self.session()?.ok_or_else(|| {
                    error(
                        ErrorCode::NoSession,
                        "nothing is set up here yet; run `ata start` first",
                    )
                })?;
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

    /// Write an object under its digest name unless that file already holds these bytes, replacing
    /// a damaged one; the caller has checked `bytes` against `expected` and syncs the directory.
    fn publish_object(&mut self, expected: String, bytes: &[u8]) -> Result<(), ApiError> {
        let path = self.object_path(&expected)?;
        if read_bytes(&path)?.is_some_and(|existing| existing == bytes) {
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

struct LocalPaths {
    enrollment: String,
    key: PathBuf,
    head: PathBuf,
    session: PathBuf,
    private: PathBuf,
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

fn resolve_authority_dirs(
    canonical_root: &Path,
    authority: &Authority,
) -> Result<ByProjects, ApiError> {
    let (base, dirs) = match authority {
        Authority::KeyDir(dir) | Authority::ByProject(dir) => (
            dir.clone(),
            ByProjects {
                keys: dir.clone(),
                heads: dir.join(".heads"),
                sessions: dir.join(".sessions"),
                private_root: dir.join(".private"),
            },
        ),
        Authority::DefaultXdg => {
            let data = env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| env::home_dir().map(|path| path.join(".local/share")))
                .ok_or_else(|| {
                    error(
                        ErrorCode::StorageFailure,
                        "no user data directory for signing authority",
                    )
                })?
                .join("ata");
            (
                data.clone(),
                ByProjects {
                    keys: data.join("keys"),
                    heads: data.join("heads"),
                    sessions: data.join("sessions"),
                    private_root: data.join("private"),
                },
            )
        }
    };
    ensure_outside_checkout(&base, canonical_root)?;
    Ok(dirs)
}

fn read_verified_session_for(
    canonical_root: &Path,
    dir: &Path,
    authority: &Authority,
) -> Result<Option<Session>, ApiError> {
    let dirs = resolve_authority_dirs(canonical_root, authority)?;
    let path = dir.join("session.json");
    let session: Option<Session> = if state_path(dir, true)? {
        read_string(&path)?
            .map(|text| parse_at(&path, &text))
            .transpose()?
    } else {
        None
    };
    match authority {
        Authority::DefaultXdg | Authority::KeyDir(_) => {
            let local = dirs.scoped(&root_scope(canonical_root));
            verify_session_against_local(&path, session, &local)
        }
        Authority::ByProject(_) => {
            let Some(session) = session else {
                return Ok(None);
            };
            let local = dirs.scoped(&session.project_id);
            verify_session_against_local(&path, Some(session), &local)
        }
    }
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

fn read_key(path: &Path) -> Result<Option<SigningKey>, ApiError> {
    read_bytes(path)?
        .map(|bytes| {
            bytes
                .try_into()
                .map(SigningKey::new)
                .map_err(|_| invalid_at(path, "expected a 32-octet local key"))
        })
        .transpose()
}

fn enroll(path: &Path) -> Result<SigningKey, ApiError> {
    if let Some(key) = read_key(path)? {
        return Ok(key);
    }
    let mut bytes = [0; 32];
    entropy(&mut bytes)?;
    atomic_write(path, &bytes, true)?;
    Ok(SigningKey::new(bytes))
}

fn pin_head(path: &Path, head: &Head) -> Result<(), ApiError> {
    atomic_write(path, head.to_canonical().as_bytes(), true)
}

fn read_session_pin(path: &Path) -> Result<Option<String>, ApiError> {
    read_string(path)?
        .map(|text| {
            let valid = text.strip_prefix("sha256:").is_some_and(|hex| {
                hex.len() == 64
                    && hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            });
            if valid {
                Ok(text)
            } else {
                Err(invalid_at(path, "expected a canonical sha256 session pin"))
            }
        })
        .transpose()
}

fn pin_session(path: &Path, session_digest: &str) -> Result<(), ApiError> {
    atomic_write(path, session_digest.as_bytes(), true)
}

fn ensure_outside_checkout(authority: &Path, canonical_root: &Path) -> Result<(), ApiError> {
    let absolute = if authority.is_absolute() {
        authority.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|err| io_error(authority, err))?
            .join(authority)
    };
    let resolved = resolve_as_created(&absolute)?;
    if resolved.starts_with(canonical_root) {
        return Err(error(
            ErrorCode::InvalidRequest,
            format!(
                "local authority directory {} must be outside the project checkout {}",
                authority.display(),
                canonical_root.display()
            ),
        ));
    }
    Ok(())
}

/// Resolve an absolute path to where creating it would land, one component at a time:
/// existing components resolve their symbolic links, and `..` then leaves the resolved
/// directory, so `<link>/..` is the link target's parent rather than the link's.
fn resolve_as_created(path: &Path) -> Result<PathBuf, ApiError> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let next = resolved.join(part);
                resolved = match fs::canonicalize(&next) {
                    Ok(real) => real,
                    // A dangling symbolic link would redirect creation to an unchecked place.
                    Err(err)
                        if err.kind() == io::ErrorKind::NotFound
                            && fs::symlink_metadata(&next).is_err_and(|missing| {
                                missing.kind() == io::ErrorKind::NotFound
                            }) =>
                    {
                        next
                    }
                    Err(err) => return Err(io_error(&next, err)),
                };
            }
        }
    }
    Ok(resolved)
}

/// Canonical lock paths held by a transaction in this process.
static HELD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Exclusive hold on a project's `.ata/lock`.
///
/// On Unix this is a POSIX record lock (`fcntl` `F_SETLK`), not `flock`: a child forked by
/// another thread duplicates every descriptor until it execs, and an `flock` lock follows those
/// duplicates, so it would stay taken for a moment after its owner released it. Record locks
/// belong to the process and are never inherited. Because they belong to the process, `HELD`
/// keeps two transactions of one process apart, and the lock file is opened only while its path
/// is held there: closing any descriptor of the file drops the process's record lock.
struct ProjectLock {
    /// Closed before `path` leaves `HELD`.
    file: Option<File>,
    path: PathBuf,
}

impl ProjectLock {
    fn acquire(path: &Path) -> Result<Self, ApiError> {
        if !HELD
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_path_buf())
        {
            return Err(locked());
        }
        let mut lock = Self {
            file: None,
            path: path.to_path_buf(),
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|err| io_error(path, err))?;
        lock_exclusive(&file, path)?;
        lock.file = Some(file);
        Ok(lock)
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        drop(self.file.take());
        HELD.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.path);
    }
}

#[cfg(unix)]
fn lock_exclusive(file: &File, path: &Path) -> Result<(), ApiError> {
    use rustix::fs::{FlockOperation, fcntl_lock};
    use rustix::io::Errno;
    match fcntl_lock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(()),
        Err(Errno::AGAIN | Errno::ACCESS) => Err(locked()),
        Err(err) => Err(io_error(path, err.into())),
    }
}

/// Windows handles are not inherited by child processes, so the file lock cannot outlive its
/// owner there.
#[cfg(windows)]
fn lock_exclusive(file: &File, path: &Path) -> Result<(), ApiError> {
    file.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => locked(),
        std::fs::TryLockError::Error(err) => io_error(path, err),
    })
}

fn locked() -> ApiError {
    error(ErrorCode::Locked, "project is locked")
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

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
    state_path(path.parent().expect("state file directory"), true)?;
    state_path(path, false)?;
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error(path, err)),
    }
}

fn read_string(path: &Path) -> Result<Option<String>, ApiError> {
    read_bytes(path)?
        .map(|bytes| String::from_utf8(bytes).map_err(|err| invalid_at(path, &err.to_string())))
        .transpose()
}

/// Fill `bytes` with operating-system cryptographic randomness.
pub fn entropy(bytes: &mut [u8]) -> Result<(), ApiError> {
    getrandom::fill(bytes)
        .map_err(|err| error(ErrorCode::StorageFailure, format!("OS randomness: {err}")))
}

fn random_hex<const N: usize>() -> Result<String, ApiError> {
    let mut bytes = [0; N];
    entropy(&mut bytes)?;
    let mut text = String::with_capacity(N * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to a string");
    }
    Ok(text)
}

fn state_path(path: &Path, directory: bool) -> Result<bool, ApiError> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            } =>
        {
            Ok(true)
        }
        Ok(_) => Err(invalid_at(
            path,
            "expected an ordinary state file or directory",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_error(path, err)),
    }
}

fn ensure_directory(path: &Path, private: bool) -> Result<(), ApiError> {
    if path.as_os_str().is_empty() || state_path(path, true)? {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        ensure_directory(parent, private)?;
    }
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        if private {
            builder.mode(0o700);
        }
        builder
    };
    #[cfg(not(unix))]
    let builder = {
        let _ = private;
        fs::DirBuilder::new()
    };
    match builder.create(path) {
        Ok(()) => {
            if let Some(parent) = path.parent() {
                sync_dir(parent)?;
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && state_path(path, true)? => Ok(()),
        Err(err) => Err(io_error(path, err)),
    }
}

fn temporary_file(dir: &Path, contents: &[u8], private: bool) -> Result<PathBuf, ApiError> {
    let path = dir.join(format!(".write-{}", random_hex::<16>()?));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(&path).map_err(|err| io_error(&path, err))?;
    file.write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|err| io_error(&path, err))?;
    Ok(path)
}

fn atomic_write(path: &Path, contents: &[u8], private: bool) -> Result<(), ApiError> {
    let parent = path.parent().expect("state file directory");
    ensure_directory(parent, private)?;
    let temporary = temporary_file(parent, contents, private)?;
    fs::rename(&temporary, path).map_err(|err| io_error(path, err))?;
    sync_dir(parent)
}

fn sync_dir(path: &Path) -> Result<(), ApiError> {
    #[cfg(unix)]
    {
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        fs::File::open(path)
            .and_then(|dir| dir.sync_all())
            .map_err(|err| io_error(path, err))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ata_types::state::{RecordEntry, RecordEvent};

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
                    extends: None,
                    added: None,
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
        let line = tx
            .commit(publish("object"), vec![staged("object")])
            .unwrap();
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
                manifest_name: Some("test".into()),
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
                manifest_name: Some("test".into()),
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
    #[cfg(unix)]
    fn a_child_holding_the_lock_descriptor_does_not_hold_the_lock() {
        use rustix::io::{FdFlags, fcntl_setfd};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let lock = ProjectLock::acquire(&path).unwrap();
        // Every forked child holds the descriptor until it execs; this one keeps it for good.
        fcntl_setfd(lock.file.as_ref().unwrap(), FdFlags::empty()).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        drop(lock);
        let reacquired = ProjectLock::acquire(&path);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(reacquired.is_ok(), "{:?}", reacquired.err());
    }
}
