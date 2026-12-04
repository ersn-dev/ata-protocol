//! File-based state store: migration state lives as files inside the repo.

use std::env;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ata_types::api::{ApiError, ErrorCode};
use ata_types::json::digest;
use ata_types::state::{
    Artifact, AuditEvent, DecisionEvent, RoleBinding, SESSION_SCHEMA, Session, SigningKey, Store,
    StoreTransaction,
};

/// Repository-local filesystem implementation of the state store.
pub struct FsStore {
    root: PathBuf,
    key_dir: Option<PathBuf>,
}

impl FsStore {
    /// Use the repository root and the user's XDG data directory.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            key_dir: None,
        }
    }

    /// Override the private key directory, for isolated tests or embedders.
    pub fn with_key_dir(root: PathBuf, key_dir: PathBuf) -> Self {
        Self {
            root,
            key_dir: Some(key_dir),
        }
    }
}

impl Store for FsStore {
    fn lock(&self) -> Result<Box<dyn StoreTransaction>, ApiError> {
        let dir = self.root.join(".ata");
        check_path_type(&dir, true)?;
        fs::create_dir_all(&dir).map_err(|e| io_error(&dir, e))?;
        let path = dir.join("lock");
        check_path_type(&path, false)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| io_error(&path, e))?;
        file.try_lock().map_err(|err| match err {
            TryLockError::WouldBlock => error(ErrorCode::Locked, "repository is locked".into()),
            TryLockError::Error(err) => io_error(&path, err),
        })?;
        let transaction = Transaction {
            dir,
            key_dir: self.key_dir.clone(),
            _lock: file,
        };
        transaction.recover()?;
        Ok(Box::new(transaction))
    }
}

struct Transaction {
    dir: PathBuf,
    key_dir: Option<PathBuf>,
    _lock: File,
}

impl StoreTransaction for Transaction {
    fn session(&self) -> Result<Option<Session>, ApiError> {
        let path = self.dir.join("session.json");
        read_optional(&path)?
            .map(|text| parse_at(&path, &text))
            .transpose()
    }

    fn initialize(
        &mut self,
        source: RoleBinding,
        target: RoleBinding,
        out: String,
    ) -> Result<Session, ApiError> {
        if self.session()?.is_some() {
            return Err(error(
                ErrorCode::AlreadyInitialized,
                "session already exists".into(),
            ));
        }
        let session = Session {
            schema: SESSION_SCHEMA.into(),
            repo_id: random_id()?,
            source,
            target,
            out,
        };
        let text = session.to_canonical();
        text.parse::<Session>()
            .map_err(|err| error(ErrorCode::InvalidRequest, err.message))?;
        self.signing_key(session.repo_id.clone())?;
        self.atomic_write(
            &self.dir.join(".gitignore"),
            b"/lock\n/.pending\n/.pending.tmp\n/.write\n",
        )?;
        self.atomic_write(&self.dir.join("session.json"), text.as_bytes())?;
        Ok(session)
    }

    fn artifact(&self, artifact: Artifact) -> Result<Option<String>, ApiError> {
        read_optional(&self.artifact_path(artifact))
    }

    fn decisions(&self) -> Result<Vec<DecisionEvent>, ApiError> {
        read_log(&self.dir.join("decisions.jsonl"))
    }

    fn audit(&self) -> Result<Vec<AuditEvent>, ApiError> {
        read_log(&self.dir.join("audit.jsonl"))
    }

    fn append_decision(&mut self, event: DecisionEvent) -> Result<(), ApiError> {
        let mut line = event.to_canonical();
        line.parse::<DecisionEvent>()?;
        line.push('\n');
        append(&self.dir.join("decisions.jsonl"), line.as_bytes())
    }

    fn commit(&mut self, event: AuditEvent, contents: Vec<String>) -> Result<(), ApiError> {
        self.recover()?;
        let mut line = event.to_canonical();
        line.parse::<AuditEvent>()?;
        line.push('\n');
        let artifacts = event.into_artifact_commits();
        if contents.len() != artifacts.len()
            || artifacts
                .iter()
                .zip(&contents)
                .any(|(entry, text)| digest(text) != entry.digest)
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "artifact digest or count differs from commit".into(),
            ));
        }
        let audit = self.dir.join("audit.jsonl");
        if artifacts.is_empty() {
            return append(&audit, line.as_bytes());
        }

        // Publish the rollback journal before replacing anything. Its audit offset identifies
        // this attempt even if a previous commit has exactly the same contents and time.
        let stage = self.dir.join(".pending.tmp");
        let pending = self.dir.join(".pending");
        fs::create_dir(&stage).map_err(|e| io_error(&stage, e))?;
        let offset = match fs::metadata(&audit) {
            Ok(meta) => meta.len(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
            Err(err) => return Err(io_error(&audit, err)),
        };
        let journal = format!("{offset}\n{line}");
        write_file(&stage.join("commit"), journal.as_bytes())?;
        for (i, entry) in artifacts.iter().enumerate() {
            if let Some(old) = read_bytes(&self.artifact_path(entry.artifact.clone()))? {
                write_file(&stage.join(i.to_string()), &old)?;
            }
        }
        sync_dir(&stage)?;
        fs::rename(&stage, &pending).map_err(|e| io_error(&pending, e))?;
        sync_dir(&self.dir)?;

        for (entry, text) in artifacts.into_iter().zip(contents) {
            self.atomic_write(&self.artifact_path(entry.artifact), text.as_bytes())?;
        }
        append(&audit, line.as_bytes())?;
        self.clear_journal()
    }

    fn verification_key(&self, repo_id: String) -> Result<Option<SigningKey>, ApiError> {
        read_key(&self.key_path(&repo_id)?)
    }

    fn signing_key(&mut self, repo_id: String) -> Result<SigningKey, ApiError> {
        let path = self.key_path(&repo_id)?;
        if let Some(key) = read_key(&path)? {
            return Ok(key);
        }
        let directory = path.parent().expect("key is in a directory");
        private_directory(directory)?;
        let mut key = [0; 32];
        fill_random(&mut key)?;
        let temporary = directory.join(format!(".key-{}", random_id()?));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|e| io_error(&temporary, e))?;
        let result = (|| {
            file.write_all(&key)
                .and_then(|()| file.sync_all())
                .map_err(|e| io_error(&temporary, e))?;
            drop(file);
            match fs::hard_link(&temporary, &path) {
                Ok(()) => {
                    sync_dir(directory)?;
                    Ok(SigningKey::new(key))
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => read_key(&path)?
                    .ok_or_else(|| {
                        error(
                            ErrorCode::StorageFailure,
                            "repository key disappeared".into(),
                        )
                    }),
                Err(err) => Err(io_error(&path, err)),
            }
        })();
        fs::remove_file(&temporary).map_err(|e| io_error(&temporary, e))?;
        result
    }
}

impl Transaction {
    fn artifact_path(&self, artifact: Artifact) -> PathBuf {
        match artifact {
            Artifact::Idl => self.dir.join("idl.json"),
            Artifact::Trace(unit) => {
                let hashed = digest(unit);
                self.dir
                    .join("traces")
                    .join(format!("{}.jsonl", &hashed[7..39]))
            }
        }
    }

    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
        let parent = path.parent().expect("artifact has a parent directory");
        check_path_type(parent, true)?;
        fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
        let temporary = self.dir.join(".write");
        remove_file(&temporary)?;
        write_file(&temporary, bytes)?;
        fs::rename(&temporary, path).map_err(|e| io_error(path, e))?;
        sync_dir(parent)?;
        if parent != self.dir {
            sync_dir(&self.dir)?;
        }
        Ok(())
    }

    fn key_path(&self, repo_id: &str) -> Result<PathBuf, ApiError> {
        if repo_id.len() != 32
            || !repo_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(error(
                ErrorCode::InvalidStateFile,
                "invalid repository id".into(),
            ));
        }
        let directory = self
            .key_dir
            .clone()
            .or_else(|| {
                let data_home = env::var_os("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .or_else(|| env::home_dir().map(|home| home.join(".local/share")))?;
                Some(data_home.join("ata/keys"))
            })
            .ok_or_else(|| {
                error(
                    ErrorCode::StorageFailure,
                    "no user data directory for the repository key".into(),
                )
            })?;
        Ok(directory.join(repo_id))
    }

    fn recover(&self) -> Result<(), ApiError> {
        let stage = self.dir.join(".pending.tmp");
        remove_dir(&stage)?;
        let pending = self.dir.join(".pending");
        let journal = pending.join("commit");
        let Some(text) = read_optional(&journal)? else {
            if pending.exists() {
                return Err(invalid_at(&journal, "missing transaction journal"));
            }
            return Ok(());
        };
        let (offset, line) = text
            .split_once('\n')
            .ok_or_else(|| invalid_at(&journal, "missing audit offset"))?;
        let offset = offset
            .parse::<u64>()
            .map_err(|_| invalid_at(&journal, "invalid audit offset"))?;
        let event: AuditEvent = parse_at(
            &journal,
            line.strip_suffix('\n')
                .ok_or_else(|| invalid_at(&journal, "unterminated commit event"))?,
        )?;
        let path = self.dir.join("audit.jsonl");
        check_path_type(&path, false)?;
        let mut audit = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_or_else(
                |err| {
                    if err.kind() == io::ErrorKind::NotFound && offset == 0 {
                        Ok(None)
                    } else {
                        Err(io_error(&path, err))
                    }
                },
                |file| Ok(Some(file)),
            )?;
        let mut tail = Vec::new();
        if let Some(file) = &mut audit {
            let length = file.metadata().map_err(|err| io_error(&path, err))?.len();
            if length < offset {
                return Err(invalid_at(
                    &path,
                    "audit log shortened during a transaction",
                ));
            }
            file.seek(SeekFrom::Start(offset))
                .and_then(|_| file.take(line.len() as u64 + 1).read_to_end(&mut tail))
                .map_err(|err| io_error(&path, err))?;
        }
        if tail == line.as_bytes() {
            return self.clear_journal();
        }
        if !line.as_bytes().starts_with(&tail) {
            return Err(invalid_at(&path, "audit log changed during a transaction"));
        }
        if !tail.is_empty() {
            let file = audit.expect("an existing log had a partial tail");
            file.set_len(offset)
                .and_then(|()| file.sync_all())
                .map_err(|e| io_error(&path, e))?;
        }
        for (i, entry) in event.into_artifact_commits().into_iter().enumerate() {
            let path = self.artifact_path(entry.artifact);
            if read_bytes(&path)?.is_some_and(|bytes| digest(bytes) == entry.digest) {
                match read_bytes(&pending.join(i.to_string()))? {
                    Some(old) => self.atomic_write(&path, &old)?,
                    None => {
                        fs::remove_file(&path).map_err(|e| io_error(&path, e))?;
                        sync_dir(path.parent().expect("artifact directory"))?;
                    }
                }
            }
        }
        self.clear_journal()
    }

    fn clear_journal(&self) -> Result<(), ApiError> {
        let stage = self.dir.join(".pending.tmp");
        let pending = self.dir.join(".pending");
        fs::rename(&pending, &stage).map_err(|e| io_error(&pending, e))?;
        sync_dir(&self.dir)?;
        remove_dir(&stage)
    }
}

fn error(code: ErrorCode, message: String) -> ApiError {
    ApiError { code, message }
}

fn io_error(path: &Path, err: io::Error) -> ApiError {
    error(
        ErrorCode::StorageFailure,
        format!("{}: {err}", path.display()),
    )
}

fn invalid_at(path: &Path, description: &str) -> ApiError {
    error(
        ErrorCode::InvalidStateFile,
        format!("{}: {description}", path.display()),
    )
}

fn parse_at<T: FromStr<Err = ApiError>>(path: &Path, text: &str) -> Result<T, ApiError> {
    text.parse()
        .map_err(|e: ApiError| invalid_at(path, &e.message))
}

fn read_log<T: FromStr<Err = ApiError>>(path: &Path) -> Result<Vec<T>, ApiError> {
    let Some(text) = read_optional(path)? else {
        return Ok(Vec::new());
    };
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(invalid_at(path, "unterminated log line"));
    }
    text.split_terminator('\n')
        .enumerate()
        .map(|(index, line)| {
            line.parse().map_err(|e: ApiError| {
                invalid_at(path, &format!("line {}: {}", index + 1, e.message))
            })
        })
        .collect()
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
    check_path_type(path.parent().expect("state file directory"), true)?;
    check_path_type(path, false)?;
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error(path, err)),
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, ApiError> {
    read_bytes(path)?
        .map(|bytes| String::from_utf8(bytes).map_err(|e| invalid_at(path, &e.to_string())))
        .transpose()
}

fn read_key(path: &Path) -> Result<Option<SigningKey>, ApiError> {
    read_bytes(path)?
        .map(|bytes| {
            bytes.try_into().map(SigningKey::new).map_err(|_| {
                error(
                    ErrorCode::StorageFailure,
                    "expected a 32-octet repository key".into(),
                )
            })
        })
        .transpose()
}

fn fill_random(bytes: &mut [u8]) -> Result<(), ApiError> {
    getrandom::fill(bytes)
        .map_err(|e| error(ErrorCode::StorageFailure, format!("OS randomness: {e}")))
}

fn random_id() -> Result<String, ApiError> {
    let mut bytes = [0; 16];
    fill_random(&mut bytes)?;
    let mut id = String::with_capacity(32);
    for byte in bytes {
        write!(id, "{byte:02x}").expect("writing to a string");
    }
    Ok(id)
}

fn private_directory(path: &Path) -> Result<(), ApiError> {
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.create(path).map_err(|e| io_error(path, e))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(path, e))
}

fn append(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    check_path_type(path, false)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_error(path, e))?;
    sync_dir(path.parent().expect("log directory"))
}

fn sync_dir(path: &Path) -> Result<(), ApiError> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|file| file.sync_all())
            .map_err(|e| io_error(path, e))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn remove_dir(path: &Path) -> Result<(), ApiError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(path, err)),
    }
}

fn remove_file(path: &Path) -> Result<(), ApiError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(path, err)),
    }
}

fn check_path_type(path: &Path, directory: bool) -> Result<(), ApiError> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            } =>
        {
            Ok(())
        }
        Ok(_) => Err(invalid_at(
            path,
            "expected an ordinary state file or directory",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(path, err)),
    }
}

#[cfg(test)]
mod tests;
