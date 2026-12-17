//! Target workspace paths: resolve the session workspace and stage it for local gates.

use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use ata_types::api::{ApiError, ErrorCode};

pub(super) fn resolve(root: &Path, workspace: &str, code: ErrorCode) -> Result<PathBuf, ApiError> {
    resolve_workspace(root, workspace).map_err(|message| ApiError { code, message })
}

fn resolve_workspace(root: &Path, workspace: &str) -> Result<PathBuf, String> {
    if workspace.contains(['\\', ':', '\0'])
        || workspace.split('/').any(|part| matches!(part, "" | ".."))
    {
        return Err("workspace must be a project-relative directory".into());
    }
    let path = root.join(workspace);
    let state = root.join(".ata");
    let boundary = || "workspace must be inside the project and outside .ata".to_owned();
    if path.starts_with(&state) {
        return Err(boundary());
    }
    let state = match fs::canonicalize(&state) {
        Ok(resolved) => resolved,
        Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::symlink_metadata(&state) {
            Err(missing) if missing.kind() == io::ErrorKind::NotFound => state,
            _ => return Err(format!("cannot resolve .ata: {err}")),
        },
        Err(err) => return Err(format!("cannot resolve .ata: {err}")),
    };

    // The target may create the workspace. Resolve its longest existing ancestor, but
    // don't mistake a broken symlink for a non-existent component the target can create.
    let mut ancestor = path.as_path();
    let resolved = loop {
        match fs::canonicalize(ancestor) {
            Ok(resolved) => break resolved,
            Err(err) if err.kind() == io::ErrorKind::NotFound && ancestor != root => {
                match fs::symlink_metadata(ancestor) {
                    Err(missing) if missing.kind() == io::ErrorKind::NotFound => {
                        ancestor = ancestor
                            .parent()
                            .expect("the workspace is below the project");
                    }
                    _ => {
                        return Err(format!(
                            "cannot resolve workspace ancestor {ancestor:?}: {err}"
                        ));
                    }
                }
            }
            Err(err) => {
                return Err(format!(
                    "cannot resolve workspace ancestor {ancestor:?}: {err}"
                ));
            }
        }
    };
    if !resolved.is_dir() {
        return Err(format!(
            "workspace ancestor {ancestor:?} is not a directory"
        ));
    }
    let suffix = path
        .strip_prefix(ancestor)
        .expect("the workspace contains its ancestor");
    let workspace = if suffix.as_os_str().is_empty() {
        resolved
    } else {
        resolved.join(suffix)
    };
    if !workspace.starts_with(root) || workspace == root || workspace.starts_with(&state) {
        return Err(boundary());
    }
    Ok(workspace)
}

/// A private temporary directory holding only the staged target workspace, cleaned up on drop.
pub(crate) struct StagedWorkspace {
    pub(crate) root: PathBuf,
    pub(crate) workspace: PathBuf,
}

impl StagedWorkspace {
    pub(crate) fn create(
        project_root: &Path,
        project_workspace: &Path,
        workspace_rel: &str,
        original_files: &[(String, PathBuf)],
    ) -> Result<Self, ApiError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let raw_root = loop {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = env::temp_dir().join(format!("ata-stage-{pid}-{nanos:x}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(ApiError {
                        code: ErrorCode::StorageFailure,
                        message: format!("{}: {err}", candidate.display()),
                    });
                }
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) = fs::set_permissions(&raw_root, fs::Permissions::from_mode(0o700)) {
                let _ = fs::remove_dir_all(&raw_root);
                return Err(ApiError {
                    code: ErrorCode::StorageFailure,
                    message: format!("{}: {err}", raw_root.display()),
                });
            }
        }
        let root = fs::canonicalize(&raw_root).unwrap_or(raw_root);
        let workspace = if workspace_rel == "." {
            root.clone()
        } else {
            root.join(workspace_rel)
        };
        let guard = Self {
            root: root.clone(),
            workspace: workspace.clone(),
        };

        if project_workspace.exists() {
            copy_workspace_tree(project_root, project_workspace, &workspace, original_files)?;
        }
        Ok(guard)
    }
}

impl Drop for StagedWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_workspace_tree(
    project_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    original_files: &[(String, PathBuf)],
) -> Result<(), ApiError> {
    fs::create_dir_all(dst_dir).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", dst_dir.display()),
    })?;
    let entries = fs::read_dir(src_dir).map_err(|err| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", src_dir.display()),
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", src_dir.display()),
        })?;
        let name = entry.file_name();
        if name == ".git" || name == ".ata" {
            continue;
        }
        let src_path = entry.path();
        if let Ok(rel_from_root) = src_path.strip_prefix(project_root)
            && original_files
                .iter()
                .any(|(_, orig)| rel_from_root == orig || rel_from_root.starts_with(orig))
        {
            continue;
        }
        let dst_path = dst_dir.join(&name);
        let meta = fs::symlink_metadata(&src_path).map_err(|err| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", src_path.display()),
        })?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            copy_workspace_tree(project_root, &src_path, &dst_path, original_files)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|err| ApiError {
                code: ErrorCode::StorageFailure,
                message: format!("{} -> {}: {err}", src_path.display(), dst_path.display()),
            })?;
        } else if file_type.is_symlink() {
            // Only copy symlinked files if the resolved target is a regular file inside the
            // workspace and not one of the declared original files.
            if let Ok(resolved) = fs::canonicalize(&src_path)
                && resolved.starts_with(src_dir)
                && resolved.is_file()
            {
                let is_orig = resolved.strip_prefix(project_root).is_ok_and(|rel| {
                    original_files
                        .iter()
                        .any(|(_, orig)| rel == orig || rel.starts_with(orig))
                });
                if !is_orig {
                    fs::copy(&resolved, &dst_path).map_err(|err| ApiError {
                        code: ErrorCode::StorageFailure,
                        message: format!("{} -> {}: {err}", resolved.display(), dst_path.display()),
                    })?;
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn path_present(path: &Path) -> bool {
    path.exists() || fs::symlink_metadata(path).is_ok()
}

pub(crate) fn portable_slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}
