//! Pinned tool snapshots: materializing the session's active snapshot into a private
//! temporary directory that is removed on drop.

use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Component, Path, PathBuf},
};

use ata_host::MANIFEST_FILE;
use ata_host::store::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode},
    json::{parse_strict, serde_json::Value as Json},
    state::{Event, Store, StoreTransaction, ToolSnapshot},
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
        let mut manifest_dir = root.clone();
        for i in 0..depth {
            manifest_dir.push(format!("d{i}"));
        }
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

        let manifest_bytes = tx.object_bytes(snapshot.manifest.clone())?.ok_or_else(|| {
            invalid_state(format!(
                "snapshotted manifest object {} is missing",
                snapshot.manifest
            ))
        })?;
        fs::write(&guard.manifest_path, manifest_bytes)
            .map_err(|err| storage_error(&guard.manifest_path, err))?;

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
            fs::write(&target, bytes).map_err(|err| storage_error(&target, err))?;
            #[cfg(unix)]
            if entry.executable {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&target, fs::Permissions::from_mode(0o755))
                    .map_err(|err| storage_error(&target, err))?;
            }
        }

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

pub(crate) fn materialize_active_snapshot(
    store: &FsStore,
) -> Result<(MaterializedTool, PathBuf), ApiError> {
    let mut tx = store.lock()?;
    let active = active_snapshot(tx.as_mut())?.ok_or_else(|| ApiError {
        code: ErrorCode::InvalidStateFile,
        message: "snapshotted session has no snapshot event in history".into(),
    })?;
    let materialized = MaterializedTool::materialize(tx.as_ref(), &active.descriptor)?;
    let manifest_path = materialized.manifest_path();
    Ok((materialized, manifest_path))
}

/// The snapshot whose tool runs.
struct ActiveSnapshot {
    descriptor: ToolSnapshot,
    /// Whether the event that pinned it is in the trusted history. After a recovery it is not,
    /// until the snapshot is replaced.
    trusted: bool,
}

/// The latest snapshot of the trusted history or, when it has none, the latest one before it.
fn active_snapshot(tx: &mut dyn StoreTransaction) -> Result<Option<ActiveSnapshot>, ApiError> {
    let history = tx.history()?;
    let latest = |trusted: bool| {
        let mut events = history.events.iter().rev();
        events.find_map(|line| match &line.event {
            Event::Snapshot(event) if history.trusts(line.seq) == trusted => {
                Some((event.snapshot_digest.clone(), trusted))
            }
            _ => None,
        })
    };
    let Some((snapshot_digest, trusted)) = latest(true).or_else(|| latest(false)) else {
        return Ok(None);
    };
    let descriptor_text = tx
        .object(snapshot_digest.clone())?
        .ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!("tool snapshot descriptor {snapshot_digest} is missing"),
        })?;
    Ok(Some(ActiveSnapshot {
        descriptor: descriptor_text.parse()?,
        trusted,
    }))
}

/// Whether the trusted history says that the tool that runs was pinned. The other functions
/// here only name what runs, which proves nothing about who pinned it.
pub(crate) fn active_snapshot_is_trusted(store: &FsStore) -> Result<bool, ApiError> {
    let mut tx = store.lock()?;
    Ok(active_snapshot(tx.as_mut())?.is_some_and(|active| active.trusted))
}

/// Read and parse the manifest JSON of the active tool snapshot, if any. After a recovery its
/// event may be untrusted ([`active_snapshot_is_trusted`]).
pub(crate) fn active_snapshot_manifest(store: &FsStore) -> Result<Option<Json>, ApiError> {
    let mut tx = store.lock()?;
    let Some(ActiveSnapshot { descriptor, .. }) = active_snapshot(tx.as_mut())? else {
        return Ok(None);
    };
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
    let manifest = parse_strict(&manifest_text).map_err(|err| {
        invalid_state(format!(
            "snapshotted manifest object {} is invalid JSON: {err}",
            descriptor.manifest
        ))
    })?;
    Ok(Some(manifest))
}

/// Read the raw bytes of a bound file in the active tool snapshot by its manifest-relative path.
pub(crate) fn active_snapshot_file_bytes(
    store: &FsStore,
    rel_path: &str,
) -> Result<Option<Vec<u8>>, ApiError> {
    let mut tx = store.lock()?;
    let Some(ActiveSnapshot { descriptor, .. }) = active_snapshot(tx.as_mut())? else {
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

fn invalid_state(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidStateFile,
        message,
    }
}
