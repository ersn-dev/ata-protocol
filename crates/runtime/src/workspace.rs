use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ata_types::{
    api::{ApiError, ErrorCode},
    sides::is_identifier,
    state::SideBinding,
};

pub(super) fn resolve(
    root: &Path,
    original: &SideBinding,
    target: &SideBinding,
    workspace: &str,
    code: ErrorCode,
) -> Result<PathBuf, ApiError> {
    for (kind, binding) in [("original", original), ("target", target)] {
        for (field, identifier) in [("tool", &binding.tool), ("side", &binding.side)] {
            if !is_identifier(identifier) {
                return Err(ApiError {
                    code,
                    message: format!("invalid {kind} {field} identifier {identifier:?}"),
                });
            }
        }
    }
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
