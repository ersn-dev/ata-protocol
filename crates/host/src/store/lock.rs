//! Exclusive per-project lock (`.ata/lock`) held by a store transaction.
//!
//! - `ProjectLock`: POSIX record lock (Windows: file lock) plus in-process exclusion.
//! - `locked`: the `Locked` error returned when the project is already held.
//! - tests (private): a child that inherits the lock descriptor does not keep the lock.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ata_types::api::{ApiError, ErrorCode};

use super::files::{error, io_error};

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
pub(super) struct ProjectLock {
    /// Closed before `path` leaves `HELD`.
    file: Option<File>,
    path: PathBuf,
}

impl ProjectLock {
    pub(super) fn acquire(path: &Path) -> Result<Self, ApiError> {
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

pub(super) fn locked() -> ApiError {
    error(ErrorCode::Locked, "project is locked")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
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
