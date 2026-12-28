//! Pinned tool snapshots: materializing the session's active snapshot into a private
//! temporary directory that is removed on drop.

use std::{
    collections::HashSet,
    env,
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Component, Path, PathBuf},
};

use ata_host::MANIFEST_FILE;
use ata_host::store::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode},
    json::{parse_strict, serde_json::Value as Json},
    state::{Event, History, Store, StoreTransaction, ToolSnapshot},
};

/// A materialized tool snapshot on disk, removed automatically when dropped.
pub(crate) struct MaterializedTool {
    root: PathBuf,
    manifest_path: PathBuf,
}

impl MaterializedTool {
    /// Materialize a content-addressed [`ToolSnapshot`] from the store into a private temporary directory.
    pub(crate) fn materialize(
        tx: &dyn StoreTransaction,
        snapshot: &ToolSnapshot,
    ) -> Result<Self, ApiError> {
        let mut suffix = String::with_capacity(16);
        for byte in tx.random_bytes(8)? {
            write!(suffix, "{byte:02x}").expect("writing to string");
        }
        let root = env::temp_dir().join(format!("ata-snapshot-{}-{suffix}", std::process::id()));
        let depth = max_parent_depth(snapshot);
        let manifest_dir = manifest_dir(&root, depth);
        fs::create_dir(&root).map_err(|err| storage_error(&root, err))?;
        let guard = Self {
            root: root.clone(),
            manifest_path: manifest_dir.join(MANIFEST_FILE),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .map_err(|err| storage_error(&root, err))?;
        }
        if depth > 0 {
            fs::create_dir_all(&manifest_dir).map_err(|err| storage_error(&manifest_dir, err))?;
        }

        for entry in &snapshot.files {
            let target = resolve_relative(&manifest_dir, &entry.path);
            if !target.starts_with(&root) {
                return Err(invalid_state(format!(
                    "snapshot file {:?} escapes materialization directory",
                    entry.path
                )));
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|err| storage_error(parent, err))?;
            }
            let bytes = tx.object_bytes(entry.digest.clone())?.ok_or_else(|| {
                invalid_state(format!(
                    "snapshotted file object {} ({}) is missing",
                    entry.digest, entry.path
                ))
            })?;
            write_new(&target, &bytes)?;
            #[cfg(unix)]
            if entry.executable {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&target, fs::Permissions::from_mode(0o755))
                    .map_err(|err| storage_error(&target, err))?;
            }
        }
        // Last, and like every file only where nothing is yet: the manifest that is loaded is the
        // one that the descriptor names, also where the file system takes two names for one.
        let manifest_bytes = tx.object_bytes(snapshot.manifest.clone())?.ok_or_else(|| {
            invalid_state(format!(
                "snapshotted manifest object {} is missing",
                snapshot.manifest
            ))
        })?;
        write_new(&guard.manifest_path, &manifest_bytes)?;

        Ok(guard)
    }

    pub(crate) fn manifest_path(&self) -> PathBuf {
        self.manifest_path.clone()
    }
}

impl Drop for MaterializedTool {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// What a caller does with the pinned copy of the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// Run its commands. Only the trusted history can name such a copy.
    Run,
    /// Show how the migration stands, also while its history is not trusted.
    Read,
}

pub(crate) fn materialize_active_snapshot(
    store: &FsStore,
    used: Use,
) -> Result<(MaterializedTool, PathBuf), ApiError> {
    let mut tx = store.lock()?;
    let descriptor = active_snapshot(tx.as_mut(), used)?
        .ok_or_else(|| invalid_state("snapshotted session has no snapshot event in history"))?;
    let materialized = MaterializedTool::materialize(tx.as_ref(), &descriptor)?;
    let manifest_path = materialized.manifest_path();
    Ok((materialized, manifest_path))
}

/// Refuse a pinned copy that may not run, before anything is read from it.
pub(crate) fn require_runnable(store: &FsStore) -> Result<(), ApiError> {
    active_snapshot(store.lock()?.as_mut(), Use::Run).map(drop)
}

/// The digest of the latest snapshot in the trusted part of the history, or in the other part.
fn latest_snapshot(history: &History, trusted: bool) -> Option<&str> {
    let mut events = history.events.iter().rev();
    events.find_map(|line| match &line.event {
        Event::Snapshot(event) if history.trusts(line.seq) == trusted => {
            Some(event.snapshot_digest.as_str())
        }
        _ => None,
    })
}

/// The snapshot in use. After a recovery it is never the one from before, which anyone can have
/// written into the log.
fn active_snapshot(
    tx: &mut dyn StoreTransaction,
    used: Use,
) -> Result<Option<ToolSnapshot>, ApiError> {
    let history = tx.history()?;
    let digest = match latest_snapshot(&history, true) {
        Some(digest) => digest,
        None if history.trusted_from.is_some() && history.recovery.is_some() => {
            return Err(unauthenticated(
                "the pinned copy of the manifest and its files is from before the recovery and nobody confirmed it, so nothing of it runs. A person has to check the manifest in the project and pin it in a terminal: ata snapshot",
            ));
        }
        None if history.trusted_from.is_none() && used == Use::Run => {
            return Err(needs_recovery());
        }
        None => match latest_snapshot(&history, false) {
            Some(digest) => digest,
            None => return Ok(None),
        },
    };
    read_descriptor(tx, digest).map(Some)
}

/// The one place where a copy is read, whatever it is read for.
fn read_descriptor(tx: &dyn StoreTransaction, digest: &str) -> Result<ToolSnapshot, ApiError> {
    let descriptor: ToolSnapshot = tx
        .object(digest.to_owned())?
        .ok_or_else(|| invalid_state(format!("tool snapshot descriptor {digest} is missing")))?
        .parse()?;
    require_own_places(&descriptor)?;
    Ok(descriptor)
}

/// Refuse a copy in which a file would take the place of the manifest or of another file: what
/// is shown of it would not be what runs.
fn require_own_places(snapshot: &ToolSnapshot) -> Result<(), ApiError> {
    let manifest_dir = manifest_dir(Path::new(""), max_parent_depth(snapshot));
    let manifest = manifest_dir.join(MANIFEST_FILE);
    let mut places = HashSet::new();
    for entry in &snapshot.files {
        let mut segments = entry.path.split('/');
        if segments.any(|segment| matches!(segment, "" | ".") || segment.contains(['\\', ':'])) {
            return Err(invalid_state(format!(
                "snapshot file {:?} is not a portable path",
                entry.path
            )));
        }
        let place = resolve_relative(&manifest_dir, &entry.path);
        if place == manifest {
            return Err(invalid_state(format!(
                "snapshot file {:?} would take the place of the manifest",
                entry.path
            )));
        }
        if !places.insert(place) {
            return Err(invalid_state(format!(
                "snapshot file {:?} would write one place twice",
                entry.path
            )));
        }
    }
    Ok(())
}

/// Where the manifest stands below `root`, `depth` folders down for the files beside it.
fn manifest_dir(root: &Path, depth: usize) -> PathBuf {
    let mut directory = root.to_path_buf();
    for i in 0..depth {
        directory.push(format!("d{i}"));
    }
    directory
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    fs::File::create_new(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|err| storage_error(path, err))
}

/// Said when the history of the migration is not trusted.
pub(crate) fn needs_recovery() -> ApiError {
    unauthenticated(
        "the history of this migration cannot be authenticated, so nothing from its pinned copy runs. A person has to run ata recover in a terminal",
    )
}

/// The copy that the untrusted history names.
pub(crate) struct UntrustedCopy {
    pub(crate) digest: String,
    pub(crate) descriptor: ToolSnapshot,
    pub(crate) files: MaterializedTool,
}

/// The copy that the untrusted history names last, if any.
pub(crate) fn untrusted_digest(history: &History) -> Option<String> {
    latest_snapshot(history, false).map(str::to_owned)
}

/// Read the copy named `digest`, which nobody has to trust, to show it. Runs nothing.
pub(crate) fn untrusted_copy(
    store: &FsStore,
    digest: Option<&str>,
) -> Result<UntrustedCopy, ApiError> {
    let tx = store.lock()?;
    let digest = digest.ok_or_else(|| invalid_state("the history names no pinned copy"))?;
    let descriptor = read_descriptor(tx.as_ref(), digest)?;
    Ok(UntrustedCopy {
        digest: digest.to_owned(),
        files: MaterializedTool::materialize(tx.as_ref(), &descriptor)?,
        descriptor,
    })
}

/// Read and parse the manifest JSON of the active tool snapshot, if any.
pub(crate) fn active_snapshot_manifest(store: &FsStore) -> Result<Option<Json>, ApiError> {
    let mut tx = store.lock()?;
    active_snapshot(tx.as_mut(), Use::Read)?
        .map(|descriptor| read_manifest(tx.as_ref(), &descriptor))
        .transpose()
}

fn read_manifest(tx: &dyn StoreTransaction, descriptor: &ToolSnapshot) -> Result<Json, ApiError> {
    let manifest_bytes = tx
        .object_bytes(descriptor.manifest.clone())?
        .ok_or_else(|| {
            invalid_state(format!(
                "snapshotted manifest object {} is missing",
                descriptor.manifest
            ))
        })?;
    let manifest_text = String::from_utf8(manifest_bytes).map_err(|err| {
        invalid_state(format!(
            "snapshotted manifest object {} is not UTF-8: {err}",
            descriptor.manifest
        ))
    })?;
    parse_strict(&manifest_text).map_err(|err| {
        invalid_state(format!(
            "snapshotted manifest object {} is invalid JSON: {err}",
            descriptor.manifest
        ))
    })
}

/// Read the raw bytes of a bound file in the active tool snapshot by its manifest-relative path.
pub(crate) fn active_snapshot_file_bytes(
    store: &FsStore,
    rel_path: &str,
) -> Result<Option<Vec<u8>>, ApiError> {
    let mut tx = store.lock()?;
    let Some(descriptor) = active_snapshot(tx.as_mut(), Use::Read)? else {
        return Ok(None);
    };
    let Some(entry) = descriptor.files.iter().find(|entry| entry.path == rel_path) else {
        return Ok(None);
    };
    let bytes = tx.object_bytes(entry.digest.clone())?.ok_or_else(|| {
        invalid_state(format!(
            "snapshotted file object {} ({}) is missing",
            entry.digest, entry.path
        ))
    })?;
    Ok(Some(bytes))
}

fn max_parent_depth(snapshot: &ToolSnapshot) -> usize {
    let mut max_up = 0usize;
    for entry in &snapshot.files {
        let mut depth: isize = 0;
        for segment in entry.path.split('/') {
            if segment == ".." {
                depth -= 1;
                if depth < 0 {
                    max_up = max_up.max((-depth) as usize);
                }
            } else {
                depth += 1;
            }
        }
    }
    max_up
}

fn resolve_relative(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for segment in rel.split('/') {
        if segment == ".." {
            if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                out.pop();
            }
        } else {
            out.push(segment);
        }
    }
    out
}

fn storage_error(path: &Path, err: std::io::Error) -> ApiError {
    ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", path.display()),
    }
}

fn invalid_state(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidStateFile,
        message: message.into(),
    }
}

fn unauthenticated(message: &str) -> ApiError {
    ApiError {
        code: ErrorCode::UnauthenticatedHistory,
        message: message.into(),
    }
}
