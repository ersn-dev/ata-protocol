//! Filesystem primitives of the store: error mapping, checked reads, durable atomic writes.
//!
//! - `error`, `io_error`, `invalid_at`, `parse_at`: `ApiError` constructors.
//! - `state_path`, `read_bytes`, `read_string`: reads that reject links and special files.
//! - `ensure_directory`, `temporary_file`, `atomic_write`, `sync_dir`: crash-safe writes.
//! - `entropy`, `random_hex`: OS randomness.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ata_types::api::{ApiError, ErrorCode};

pub(super) fn error(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
    }
}
pub(super) fn io_error(path: &Path, err: io::Error) -> ApiError {
    error(
        ErrorCode::StorageFailure,
        format!("{}: {err}", path.display()),
    )
}
pub(super) fn invalid_at(path: &Path, what: &str) -> ApiError {
    error(
        ErrorCode::InvalidStateFile,
        format!("{}: {what}", path.display()),
    )
}

pub(super) fn parse_at<T: FromStr<Err = ApiError>>(path: &Path, text: &str) -> Result<T, ApiError> {
    text.parse()
        .map_err(|err: ApiError| invalid_at(path, &err.message))
}

pub(super) fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
    state_path(path.parent().expect("state file directory"), true)?;
    state_path(path, false)?;
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error(path, err)),
    }
}

pub(super) fn read_string(path: &Path) -> Result<Option<String>, ApiError> {
    read_bytes(path)?
        .map(|bytes| String::from_utf8(bytes).map_err(|err| invalid_at(path, &err.to_string())))
        .transpose()
}

pub(super) fn entropy(bytes: &mut [u8]) -> Result<(), ApiError> {
    getrandom::fill(bytes)
        .map_err(|err| error(ErrorCode::StorageFailure, format!("OS randomness: {err}")))
}

pub(super) fn random_hex<const N: usize>() -> Result<String, ApiError> {
    let mut bytes = [0; N];
    entropy(&mut bytes)?;
    let mut text = String::with_capacity(N * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to a string");
    }
    Ok(text)
}

pub(super) fn state_path(path: &Path, directory: bool) -> Result<bool, ApiError> {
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

pub(super) fn ensure_directory(path: &Path, private: bool) -> Result<(), ApiError> {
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

pub(super) fn temporary_file(
    dir: &Path,
    contents: &[u8],
    private: bool,
) -> Result<PathBuf, ApiError> {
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

pub(super) fn atomic_write(path: &Path, contents: &[u8], private: bool) -> Result<(), ApiError> {
    let parent = path.parent().expect("state file directory");
    ensure_directory(parent, private)?;
    let temporary = temporary_file(parent, contents, private)?;
    fs::rename(&temporary, path).map_err(|err| io_error(path, err))?;
    sync_dir(parent)
}

pub(super) fn sync_dir(path: &Path) -> Result<(), ApiError> {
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
