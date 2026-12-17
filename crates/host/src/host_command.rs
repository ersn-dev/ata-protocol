//! Host commands (tool protocol §2.4): a command whose executable is exactly `ata` names the
//! ATA host itself. Its subcommands are the shipped language-neutral components and `default`
//! operations, so a tool binds no file for them; evidence binds the host identity instead.

use std::{
    env,
    fs::{File, Metadata},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

use ata_types::json::{
    reader_digest,
    serde_json::{Value as Json, json},
};

/// The reserved executable name of a host command.
pub(crate) const NAME: &str = "ata";

/// The `ata` executable of the running host's installation: the one next to the running
/// executable (`ata` itself, or the `ata-mcp` installed beside it), never a `PATH` entry.
pub(crate) fn executable() -> Result<PathBuf, String> {
    let current = env::current_exe().map_err(|err| format!("host executable: {err}"))?;
    let directory = current
        .parent()
        .ok_or("host executable has no parent directory")?;
    Ok(directory.join(format!("{NAME}{}", env::consts::EXE_SUFFIX)))
}

/// File metadata that changes whenever the executable at a path is rewritten or replaced. The
/// creation time catches a replacement that keeps size and mtime (a copy on Windows preserves
/// the last write time), where no inode or ctime is available.
#[derive(PartialEq)]
struct Fingerprint {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

impl Fingerprint {
    fn of(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            inode: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
}

/// Executable digests already computed by this process. Every revision, evidence and checker
/// identity binds the host identity, so one command needs it many times; hashing the whole
/// executable each time dominated command wall time. An entry is reused only while the file's
/// fingerprint is unchanged, so replacing the executable mid-process is still detected.
static DIGESTS: Mutex<Vec<(PathBuf, Fingerprint, String)>> = Mutex::new(Vec::new());

/// `{version, digest}`: this host's version and the byte digest of the executable it launches
/// for host commands.
pub(crate) fn identity(executable: &Path) -> Result<Json, String> {
    let missing = |err: std::io::Error| format!("host executable {}: {err}", executable.display());
    let file = File::open(executable).map_err(missing)?;
    let fingerprint = Fingerprint::of(&file.metadata().map_err(missing)?);
    let mut digests = DIGESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let position = digests.iter().position(|(path, _, _)| path == executable);
    let digest = match position {
        Some(index) if digests[index].1 == fingerprint => digests[index].2.clone(),
        _ => {
            let digest = reader_digest(file).map_err(missing)?;
            let entry = (executable.to_owned(), fingerprint, digest.clone());
            match position {
                Some(index) => digests[index] = entry,
                None => digests.push(entry),
            }
            digest
        }
    };
    Ok(json!({"version": env!("CARGO_PKG_VERSION"), "digest": digest}))
}

/// Whether a declared `command` argument vector names the host.
pub(crate) fn named_by(command: &Json) -> bool {
    command
        .get(0)
        .and_then(Json::as_str)
        .is_some_and(|executable| executable == NAME)
}
