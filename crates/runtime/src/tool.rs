//! Tool discovery and loading: installed tool roots, manifest lookup, and side errors.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_types::{
    api::{ApiError, ErrorCode},
    json::parse_strict,
    sides::SideError,
    state::Session,
};

use crate::RuntimeConfig;

pub(crate) fn tool_roots() -> (Vec<PathBuf>, bool) {
    if let Some(paths) = env::var_os("ATA_TOOL_PATH") {
        let roots = env::split_paths(&paths)
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        return (roots, true);
    }
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let config = xdg.or_else(|| {
        env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|home| home.join(".config"))
    });
    (
        config
            .into_iter()
            .map(|path| path.join("ata/tools"))
            .collect(),
        false,
    )
}

fn find_manifest(
    name: &str,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Option<PathBuf>, SideError> {
    for root in roots {
        let named = root.join(name);
        for (directory, direct) in
            std::iter::once((&named, false)).chain(allow_direct.then_some((root, true)))
        {
            // Named subdirectories win over direct entries within a root.
            let path = directory.join(MANIFEST_FILE);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    if !direct || matches_name(&path, &read_manifest(&path)?, name)? {
                        return Ok(Some(path));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                Err(err) => return Err(manifest_error(&path, err)),
            }
        }
    }
    Ok(None)
}

fn read_manifest(path: &Path) -> Result<String, SideError> {
    fs::read_to_string(path).map_err(|err| manifest_error(path, err))
}

fn matches_name(path: &Path, text: &str, name: &str) -> Result<bool, SideError> {
    let json = parse_strict(text).map_err(|err| manifest_error(path, err))?;
    let actual = json["name"]
        .as_str()
        .ok_or_else(|| manifest_error(path, "missing or invalid manifest name"))?;
    Ok(actual == name)
}

fn manifest_error(path: &Path, err: impl std::fmt::Display) -> SideError {
    SideError {
        message: format!("{}: {err}", path.display()),
    }
}

pub(crate) fn load(
    name: &str,
    target: Option<&str>,
    roots: &[PathBuf],
    allow_direct: bool,
) -> Result<Tool, ApiError> {
    let path = find_manifest(name, roots, allow_direct)
        .map_err(|err| side_error(name, target, err))?
        .ok_or_else(|| {
            side_error(
                name,
                target,
                SideError {
                    message: format!("tool {name:?} is not installed"),
                },
            )
        })?;
    Tool::load(path, name.to_owned(), target).map_err(|err| side_error(name, target, err))
}

pub(crate) fn side_error(tool: &str, target: Option<&str>, err: SideError) -> ApiError {
    let message = match target {
        Some(target) => format!("tool {tool:?}, target {target:?}: {}", err.message),
        None => format!("tool {tool:?}: {}", err.message),
    };
    ApiError {
        code: ErrorCode::SideFailure,
        message,
    }
}

pub(crate) fn load_live_tool(
    root: &Path,
    session: &Session,
    config: &RuntimeConfig,
) -> Result<Tool, ApiError> {
    match (&session.tool, &session.manifest) {
        (Some(name), None) => load(
            name,
            Some(&session.target),
            &config.tool_roots,
            config.allow_direct,
        ),
        (None, Some(rel)) => {
            let path = root.join(rel);
            Tool::load_manifest(path, Some(&session.target))
                .map_err(|err| side_error(rel, Some(&session.target), err))
        }
        _ => Err(ApiError {
            code: ErrorCode::InvalidStateFile,
            message: "session must specify exactly one of tool or manifest".into(),
        }),
    }
}

pub(crate) fn resolve_manifest_path(
    root: &Path,
    input: &Path,
) -> Result<(PathBuf, String), ApiError> {
    let joined = if input.is_absolute() {
        input.to_path_buf()
    } else {
        root.join(input)
    };
    let canonical = fs::canonicalize(&joined).map_err(|err| ApiError {
        code: ErrorCode::InvalidRequest,
        message: format!("{}: {err}", joined.display()),
    })?;
    let relative = canonical.strip_prefix(root).map_err(|_| ApiError {
        code: ErrorCode::InvalidRequest,
        message: format!(
            "manifest path {} must be inside the project root {}",
            input.display(),
            root.display()
        ),
    })?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => {
                let s = part.to_str().ok_or_else(|| ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "manifest path must be valid UTF-8".into(),
                })?;
                if s.contains(['\\', ':', '\0']) {
                    return Err(ApiError {
                        code: ErrorCode::InvalidRequest,
                        message: format!("invalid manifest path segment {s:?}"),
                    });
                }
                parts.push(s);
            }
            _ => {
                return Err(ApiError {
                    code: ErrorCode::InvalidRequest,
                    message: "manifest path must be a project-relative file path".into(),
                });
            }
        }
    }
    if parts.is_empty() || !canonical.is_file() {
        return Err(ApiError {
            code: ErrorCode::InvalidRequest,
            message: format!("manifest path {} must name a regular file", input.display()),
        });
    }
    let rel = parts.join("/");
    Ok((canonical, rel))
}

pub(crate) fn tool_session(root: &Path, workspace: &Path, target: &str) -> ToolSession {
    ToolSession {
        root: root.to_owned(),
        workspace: workspace.to_owned(),
        target: target.to_owned(),
    }
}
