//! Tool snapshots: materialize the active snapshot, load its tool, and replace it.

use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Component, Path, PathBuf},
};

use ata_host::{MANIFEST_FILE, Tool};
use ata_store_fs::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode, SnapshotCommit, SnapshotRequest, SnapshotResponse},
    json::digest,
    state::{Event, Session, Store, StoreTransaction, ToolSnapshot},
};

use crate::{
    RuntimeConfig,
    open::{open, project_root, store_for},
    tool::{load_live_tool, side_error},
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

pub(crate) fn load_snapshotted_tool(
    store: &FsStore,
    session: &Session,
) -> Result<(Tool, MaterializedTool), ApiError> {
    let (materialized, manifest_path) = materialize_active_snapshot(store)?;
    let tool = match &session.tool {
        Some(name) => Tool::load(manifest_path, name.clone(), Some(&session.target)),
        None => Tool::load_manifest(manifest_path, Some(&session.target)),
    }
    .map_err(|err| side_error(session.tool_reference(), Some(&session.target), err))?;
    Ok((tool, materialized))
}

fn materialize_active_snapshot(store: &FsStore) -> Result<(MaterializedTool, PathBuf), ApiError> {
    let mut tx = store.lock()?;
    let history = tx.history()?;
    let snapshot_digest = history
        .events
        .iter()
        .rev()
        .find_map(|line| match &line.event {
            Event::Snapshot(ev) if history.trusts(line.seq) => Some(ev.snapshot_digest.clone()),
            _ => None,
        })
        .or_else(|| {
            history
                .events
                .iter()
                .rev()
                .find_map(|line| match &line.event {
                    Event::Snapshot(ev) => Some(ev.snapshot_digest.clone()),
                    _ => None,
                })
        })
        .ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: "snapshotted session has no snapshot event in history".into(),
        })?;
    let descriptor_text = tx
        .object(snapshot_digest.clone())?
        .ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!("tool snapshot descriptor {snapshot_digest} is missing"),
        })?;
    let descriptor: ToolSnapshot = descriptor_text.parse()?;
    let materialized = MaterializedTool::materialize(tx.as_ref(), &descriptor)?;
    let manifest_path = materialized.manifest_path();
    Ok((materialized, manifest_path))
}

/// Replace the session's pinned tool snapshot from the current live manifest and bound files
/// using explicit configuration.
///
/// Local user channel only; refuses sessions initialized with `--no-snapshot`.
pub(crate) fn replace_snapshot(
    project: PathBuf,
    config: RuntimeConfig,
) -> Result<SnapshotResponse, ApiError> {
    let root = project_root(project.clone())?;
    let store = store_for(root.clone(), &config);
    let session = store.peek_session()?.ok_or_else(|| ApiError {
        code: ErrorCode::NoSession,
        message: "initialize a session first".into(),
    })?;
    if !session.is_snapshotted() {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message:
                "session was initialized with --no-snapshot; snapshot replacement is not applicable"
                    .into(),
        });
    }
    let live_tool = load_live_tool(&root, &session, &config)?;
    if let Some(source) = &session.source {
        if !live_tool.has_source(source) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "pinned source {source:?} is no longer declared by tool {:?}",
                    live_tool.name()
                ),
            });
        }
        if !live_tool.accepts_source(source) {
            return Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: format!(
                    "target {:?} no longer accepts pinned source {source:?}",
                    session.target
                ),
            });
        }
    }
    let (snap, objects) = live_tool
        .capture_snapshot()
        .map_err(|err| side_error(session.tool_reference(), Some(&session.target), err))?;
    let snapshot_digest = digest(snap.to_canonical());
    let mut runtime = open(project, config)?;
    runtime.api().replace_snapshot(SnapshotRequest {
        commit: SnapshotCommit {
            snapshot_digest,
            objects,
        },
    })
}
