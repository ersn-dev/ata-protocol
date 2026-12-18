//! The `http-sequence` driver's `initialize` configuration: the validated `bindings`, the app
//! and launch command resolution, and the `headers`, `timeout_seconds` and `observations` slots.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use ata_types::{json::serde_json::Value as Json, scenario::is_name};

use super::{COMPONENTS, is_header_name};
use crate::rpc::{INFRASTRUCTURE, Rpc};

const DEFAULT_TIMEOUT_SECS: f64 = 10.0;
const MAX_TIMEOUT_SECS: f64 = 600.0;

pub(super) struct Bindings {
    files: BTreeMap<String, PathBuf>,
    artifacts: BTreeMap<String, PathBuf>,
}

impl Bindings {
    pub(super) fn read(bindings: Option<&Json>) -> Result<Self, String> {
        let bindings = bindings
            .and_then(Json::as_object)
            .ok_or("bindings must be exactly {files, lock_files, artifacts}")?;
        if bindings.len() != 3
            || !bindings.contains_key("files")
            || !bindings.contains_key("lock_files")
            || !bindings.contains_key("artifacts")
        {
            return Err("bindings must be exactly {files, lock_files, artifacts}".into());
        }
        let read_map = |section: &str| -> Result<BTreeMap<String, PathBuf>, String> {
            let entries = bindings[section]
                .as_object()
                .ok_or_else(|| format!("bindings.{section} must be an object"))?;
            let mut out = BTreeMap::new();
            for (key, value) in entries {
                let path = value
                    .as_str()
                    .filter(|p| is_name(key) && !p.contains('\0') && Path::new(p).is_absolute())
                    .ok_or_else(|| {
                        format!("bindings.{section} maps binding names to absolute paths")
                    })?;
                out.insert(key.clone(), PathBuf::from(path));
            }
            Ok(out)
        };
        let files = read_map("files")?;
        let _lock_files = read_map("lock_files")?;
        let artifacts = read_map("artifacts")?;
        Ok(Self { files, artifacts })
    }

    fn resolve_ref(&self, element: &Json, what: &str) -> Result<PathBuf, String> {
        let shape = || format!("{what} reference must be {{\"file\": …}} or {{\"artifact\": …}}");
        let object = element
            .as_object()
            .filter(|object| object.len() == 1)
            .ok_or_else(shape)?;
        let (kind, value) = object.iter().next().ok_or_else(shape)?;
        let key = value
            .as_str()
            .filter(|key| !key.is_empty())
            .ok_or_else(shape)?;
        match kind.as_str() {
            "file" => self
                .files
                .get(key)
                .cloned()
                .ok_or_else(|| format!("unknown file binding {key:?}")),
            "artifact" => self
                .artifacts
                .get(key)
                .cloned()
                .ok_or_else(|| format!("unknown artifact binding {key:?}")),
            _ => Err(shape()),
        }
    }
}

pub(super) fn resolve_app(
    app: Option<&Json>,
    root: &Path,
    bindings: &Bindings,
) -> Result<PathBuf, Rpc> {
    let app = app.ok_or_else(|| Rpc::params("slot app must be a path relative to root"))?;
    match app {
        Json::String(rel) => {
            if rel.is_empty() || rel.contains('\0') || Path::new(rel).is_absolute() {
                return Err(Rpc::params("slot app must be a path relative to root"));
            }
            let app_path = normalize_path(&root.join(rel));
            if !app_path.is_file() {
                return Err(Rpc::new(
                    INFRASTRUCTURE,
                    format!("app {rel:?} is not a file under root"),
                ));
            }
            Ok(app_path)
        }
        Json::Object(_) => {
            let app_path = bindings.resolve_ref(app, "slot app").map_err(Rpc::params)?;
            if !app_path.is_file() {
                return Err(Rpc::new(
                    INFRASTRUCTURE,
                    format!("app {} is not a file", app_path.display()),
                ));
            }
            Ok(app_path)
        }
        _ => Err(Rpc::params("slot app must be a path relative to root")),
    }
}

pub(super) fn resolve_launch(
    launch: Option<&Json>,
    app_path: &Path,
    bindings: &Bindings,
) -> Result<Vec<OsString>, Rpc> {
    let Some(launch) = launch else {
        return Ok(vec![app_path.as_os_str().to_owned()]);
    };
    let items = launch
        .as_array()
        .ok_or_else(|| Rpc::params("slot launch must be an array of non-empty strings"))?;
    let mut argv = Vec::with_capacity(items.len() + 1);
    let mut has_placeholder = false;
    for item in items {
        match item {
            Json::String(s) if !s.is_empty() && !s.contains('\0') => {
                if s == "{app}" {
                    argv.push(app_path.as_os_str().to_owned());
                    has_placeholder = true;
                } else {
                    argv.push(OsString::from(s));
                }
            }
            Json::Object(_) => {
                let path = bindings
                    .resolve_ref(item, "slot launch")
                    .map_err(Rpc::params)?;
                if !path.is_file() {
                    return Err(Rpc::params(format!(
                        "slot launch binding {} is not a file",
                        path.display()
                    )));
                }
                argv.push(path.into_os_string());
            }
            _ => {
                return Err(Rpc::params(
                    "slot launch must be an array of non-empty strings or binding references",
                ));
            }
        }
    }
    if !has_placeholder {
        argv.push(app_path.as_os_str().to_owned());
    }
    Ok(argv)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(super) fn read_headers_slot(headers: Option<&Json>) -> Result<Vec<String>, String> {
    let Some(headers) = headers else {
        return Ok(Vec::new());
    };
    let items = headers
        .as_array()
        .ok_or("slot headers must be an array of distinct lowercase header names")?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let name = item
            .as_str()
            .filter(|h| is_header_name(h) && seen.insert(*h))
            .ok_or("slot headers must be an array of distinct lowercase header names")?;
        out.push(name.to_owned());
    }
    Ok(out)
}

pub(super) fn read_timeout_slot(timeout: Option<&Json>) -> Result<Duration, String> {
    let Some(timeout) = timeout else {
        return Ok(Duration::from_secs_f64(DEFAULT_TIMEOUT_SECS));
    };
    let seconds = timeout
        .as_f64()
        .filter(|s| s.is_finite() && *s > 0.0 && *s <= MAX_TIMEOUT_SECS)
        .ok_or("slot timeout_seconds must be a number in (0, 600]")?;
    Ok(Duration::from_secs_f64(seconds))
}

pub(super) fn read_observations_slot(observations: Option<&Json>) -> Result<(), String> {
    let Some(observations) = observations else {
        return Ok(());
    };
    let items = observations
        .as_array()
        .ok_or("slot observations must be an array of distinct names")?;
    let mut seen = BTreeSet::new();
    let mut unsupported = Vec::new();
    for item in items {
        let name = item
            .as_str()
            .filter(|n| seen.insert(*n))
            .ok_or("slot observations must be an array of distinct names")?;
        if !COMPONENTS.contains(&name) {
            unsupported.push(format!("{name:?}"));
        }
    }
    if !unsupported.is_empty() {
        return Err(format!(
            "unsupported observations {}",
            unsupported.join(", ")
        ));
    }
    Ok(())
}
