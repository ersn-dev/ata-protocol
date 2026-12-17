//! The local authority directory: signing key enrollment, session and head pins.

use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use ata_types::api::{ApiError, ErrorCode};
use ata_types::state::{Head, Session, SigningKey};

use super::files::{atomic_write, read_bytes, read_string, state_path};
use super::{
    Authority, ByProjects, entropy, error, invalid_at, io_error, parse_at, root_scope,
    verify_session_against_local,
};

pub(super) fn resolve_authority_dirs(
    canonical_root: &Path,
    authority: &Authority,
) -> Result<ByProjects, ApiError> {
    let (base, dirs) = match authority {
        Authority::KeyDir(dir) | Authority::ByProject(dir) => (
            dir.clone(),
            ByProjects {
                keys: dir.clone(),
                heads: dir.join(".heads"),
                sessions: dir.join(".sessions"),
                private_root: dir.join(".private"),
            },
        ),
        Authority::DefaultXdg => {
            let data = env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| env::home_dir().map(|path| path.join(".local/share")))
                .ok_or_else(|| {
                    error(
                        ErrorCode::StorageFailure,
                        "no user data directory for signing authority",
                    )
                })?
                .join("ata");
            (
                data.clone(),
                ByProjects {
                    keys: data.join("keys"),
                    heads: data.join("heads"),
                    sessions: data.join("sessions"),
                    private_root: data.join("private"),
                },
            )
        }
    };
    ensure_outside_checkout(&base, canonical_root)?;
    Ok(dirs)
}

pub(super) fn read_verified_session_for(
    canonical_root: &Path,
    dir: &Path,
    authority: &Authority,
) -> Result<Option<Session>, ApiError> {
    let dirs = resolve_authority_dirs(canonical_root, authority)?;
    let path = dir.join("session.json");
    let session: Option<Session> = if state_path(dir, true)? {
        read_string(&path)?
            .map(|text| parse_at(&path, &text))
            .transpose()?
    } else {
        None
    };
    match authority {
        Authority::DefaultXdg | Authority::KeyDir(_) => {
            let local = dirs.scoped(&root_scope(canonical_root));
            verify_session_against_local(&path, session, &local)
        }
        Authority::ByProject(_) => {
            let Some(session) = session else {
                return Ok(None);
            };
            let local = dirs.scoped(&session.project_id);
            verify_session_against_local(&path, Some(session), &local)
        }
    }
}

pub(super) fn read_key(path: &Path) -> Result<Option<SigningKey>, ApiError> {
    read_bytes(path)?
        .map(|bytes| {
            bytes
                .try_into()
                .map(SigningKey::new)
                .map_err(|_| invalid_at(path, "expected a 32-octet local key"))
        })
        .transpose()
}

pub(super) fn enroll(path: &Path) -> Result<SigningKey, ApiError> {
    if let Some(key) = read_key(path)? {
        return Ok(key);
    }
    let mut bytes = [0; 32];
    entropy(&mut bytes)?;
    atomic_write(path, &bytes, true)?;
    Ok(SigningKey::new(bytes))
}

pub(super) fn pin_head(path: &Path, head: &Head) -> Result<(), ApiError> {
    atomic_write(path, head.to_canonical().as_bytes(), true)
}

pub(super) fn read_session_pin(path: &Path) -> Result<Option<String>, ApiError> {
    read_string(path)?
        .map(|text| {
            let valid = text.strip_prefix("sha256:").is_some_and(|hex| {
                hex.len() == 64
                    && hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            });
            if valid {
                Ok(text)
            } else {
                Err(invalid_at(path, "expected a canonical sha256 session pin"))
            }
        })
        .transpose()
}

pub(super) fn pin_session(path: &Path, session_digest: &str) -> Result<(), ApiError> {
    atomic_write(path, session_digest.as_bytes(), true)
}

pub(super) fn ensure_outside_checkout(
    authority: &Path,
    canonical_root: &Path,
) -> Result<(), ApiError> {
    let absolute = if authority.is_absolute() {
        authority.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|err| io_error(authority, err))?
            .join(authority)
    };
    let resolved = resolve_as_created(&absolute)?;
    if resolved.starts_with(canonical_root) {
        return Err(error(
            ErrorCode::InvalidRequest,
            format!(
                "local authority directory {} must be outside the project checkout {}",
                authority.display(),
                canonical_root.display()
            ),
        ));
    }
    Ok(())
}

/// Resolve an absolute path to where creating it would land, one component at a time:
/// existing components resolve their symbolic links, and `..` then leaves the resolved
/// directory, so `<link>/..` is the link target's parent rather than the link's.
fn resolve_as_created(path: &Path) -> Result<PathBuf, ApiError> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let next = resolved.join(part);
                resolved = match fs::canonicalize(&next) {
                    Ok(real) => real,
                    // A dangling symbolic link would redirect creation to an unchecked place.
                    Err(err)
                        if err.kind() == io::ErrorKind::NotFound
                            && fs::symlink_metadata(&next).is_err_and(|missing| {
                                missing.kind() == io::ErrorKind::NotFound
                            }) =>
                    {
                        next
                    }
                    Err(err) => return Err(io_error(&next, err)),
                };
            }
        }
    }
    Ok(resolved)
}
