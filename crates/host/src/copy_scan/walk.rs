//! Workspace walk: collecting the target files and artifacts to scan.

use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
};

/// Directory names skipped while walking a target workspace.
const SKIPPED_DIRS: &[&str] = &[".git", ".ata", "__pycache__", "node_modules"];

pub(super) fn to_portable_path(path: &Path) -> String {
    let joined = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        path.to_string_lossy().replace('\\', "/")
    } else {
        joined
    }
}

pub(super) fn is_ignored(rel_path: &str, ignore_paths: &[String]) -> bool {
    ignore_paths.iter().any(|raw| {
        let ign = raw.trim_end_matches('/');
        if ign.is_empty() {
            return false;
        }
        rel_path == ign
            || rel_path
                .strip_prefix(ign)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

pub(super) fn collect_candidates(
    workspace: &Path,
    extra_artifacts: &[PathBuf],
) -> Result<Vec<(String, PathBuf)>, String> {
    let abs_workspace =
        std::path::absolute(workspace).map_err(|err| format!("{}: {err}", workspace.display()))?;
    let mut seen_paths = BTreeSet::new();
    let mut candidates = Vec::new();

    walk_workspace(
        &abs_workspace,
        &abs_workspace,
        &mut seen_paths,
        &mut candidates,
    )?;

    for artifact in extra_artifacts {
        if !artifact.is_file() {
            continue;
        }
        let abs_artifact = std::path::absolute(artifact)
            .map_err(|err| format!("{}: {err}", artifact.display()))?;
        if !seen_paths.insert(abs_artifact.clone()) {
            continue;
        }
        let label = match abs_artifact.strip_prefix(&abs_workspace) {
            Ok(rel) => to_portable_path(rel),
            Err(_) => abs_artifact
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| to_portable_path(&abs_artifact)),
        };
        candidates.push((label, abs_artifact));
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(candidates)
}

fn walk_workspace(
    root: &Path,
    dir: &Path,
    seen_paths: &mut BTreeSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))? {
        let entry = entry.map_err(|err| format!("{}: {err}", dir.display()))?;
        entries.push(entry);
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let name = entry.file_name();
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|err| format!("{}: {err}", path.display()))?;
        if file_type.is_dir() {
            if name
                .to_str()
                .is_some_and(|dir_name| SKIPPED_DIRS.contains(&dir_name))
            {
                continue;
            }
            walk_workspace(root, &path, seen_paths, out)?;
        } else if file_type.is_file() || (file_type.is_symlink() && path.is_file()) {
            let abs =
                std::path::absolute(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            if !seen_paths.insert(abs.clone()) {
                continue;
            }
            let rel = abs
                .strip_prefix(root)
                .map(to_portable_path)
                .unwrap_or_else(|_| to_portable_path(&abs));
            out.push((rel, abs));
        }
    }
    Ok(())
}
