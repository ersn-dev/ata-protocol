//! Durable file helpers: atomic writes, directory sync, state-path checks, and state reads.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use ata_types::api::ApiError;
use ata_types::state::LogEvent;

use super::{entropy, invalid_at, io_error};

pub(super) fn read_log(path: &Path) -> Result<(Vec<LogEvent>, u64), ApiError> {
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
