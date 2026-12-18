//! The `command` driver's `initialize` configuration: the validated `bindings` and the command
//! profile slots (`program`, `env`, `output_files`, `timeout_seconds`, `observations`).

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use ata_types::{
    json::serde_json::{Map, Value as Json},
    scenario::is_name,
};

use super::{COMPONENTS, DEFAULT_TIMEOUT, SLOTS};
use crate::rpc::{MAX_SAFE_INT, plain_extension};

/// The validated `bindings` object passed to `initialize`.
#[derive(Debug)]
pub(super) struct Bindings {
    files: BTreeMap<String, PathBuf>,
    artifacts: BTreeMap<String, PathBuf>,
}

impl Bindings {
    pub(super) fn read(bindings: Option<&Json>) -> Result<Self, String> {
        let bindings = bindings
            .and_then(Json::as_object)
            .ok_or("bindings must be an object")?;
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
                if !is_name(key) {
                    return Err(format!(
                        "bindings.{section} key {key:?} is not a valid binding name"
                    ));
                }
                let path = value
                    .as_str()
                    .filter(|path| !path.is_empty() && !path.contains('\0'))
                    .ok_or_else(|| {
                        format!("bindings.{section}.{key} must be a nonempty UTF-8 path string")
                    })?;
                if !Path::new(path).is_absolute() {
                    return Err(format!("bindings.{section}.{key} must be an absolute path"));
                }
                out.insert(key.clone(), PathBuf::from(path));
            }
            Ok(out)
        };
        let files = read_map("files")?;
        let _lock_files = read_map("lock_files")?;
        let artifacts = read_map("artifacts")?;
        Ok(Self { files, artifacts })
    }
}

/// The driver's slots, read once at `initialize`.
#[derive(Debug)]
pub(super) struct Config {
    pub(super) executable: PathBuf,
    pub(super) arguments: Vec<OsString>,
    pub(super) env: BTreeMap<String, String>,
    pub(super) output_files: Vec<(String, PathBuf)>,
    pub(super) timeout: Duration,
}

impl Config {
    pub(super) fn read(slots: &Map<String, Json>, bindings: &Bindings) -> Result<Self, String> {
        for (key, value) in slots {
            if !SLOTS.contains(&key.as_str()) && !plain_extension(key, value, "slot")? {
                return Err(format!("unknown slot {key:?}"));
            }
        }
        let program = slots
            .get("program")
            .and_then(Json::as_array)
            .filter(|program| !program.is_empty())
            .ok_or("slot program must be a nonempty array")?;
        let executable = match &program[0] {
            Json::String(name) if name.contains(['/', '\\']) => {
                return Err(format!(
                    "program executable {name:?} is a path: name it as {{\"file\": …}} or {{\"artifact\": …}}"
                ));
            }
            Json::String(name) if name.is_empty() || name.contains('\0') => {
                return Err("program executable must be a bare name or a binding reference".into());
            }
            Json::String(name) => {
                ata_host::search_path(name, &env::var_os("PATH").unwrap_or_default())?
            }
            element => {
                let path = program_binding(element, bindings)?;
                #[cfg(windows)]
                if !path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com")
                }) {
                    return Err("program executable on Windows must end in .exe or .com".into());
                }
                path
            }
        };
        if executable
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
        {
            return Err("batch files cannot be launched".into());
        }
        let arguments = program[1..]
            .iter()
            .map(|element| match element {
                Json::String(text) if text.contains('\0') => {
                    Err("program arguments cannot contain NUL".to_owned())
                }
                Json::String(text) => Ok(OsString::from(text)),
                element => program_binding(element, bindings).map(PathBuf::into_os_string),
            })
            .collect::<Result<_, _>>()?;
        let env = match slots.get("env") {
            None => BTreeMap::new(),
            Some(env) => {
                let mut vars = BTreeMap::new();
                for (key, value) in env.as_object().ok_or("slot env must be an object")? {
                    let value = value.as_str().ok_or("slot env values must be strings")?;
                    variable(key, value)?;
                    vars.insert(key.clone(), value.to_owned());
                }
                vars
            }
        };
        let mut output_files = Vec::new();
        if let Some(files) = slots.get("output_files") {
            let mut seen = BTreeSet::new();
            for file in files
                .as_array()
                .ok_or("slot output_files must be an array")?
            {
                let file = file
                    .as_str()
                    .filter(|file| seen.insert(*file))
                    .ok_or("slot output_files must hold distinct strings")?;
                let path = ata_host::portable_path(file)
                    .map_err(|_| format!("output file {file:?} is not a portable relative path"))?;
                output_files.push((file.to_owned(), path));
            }
        }
        let timeout = match slots.get("timeout_seconds") {
            None => DEFAULT_TIMEOUT,
            Some(seconds) => seconds
                .as_u64()
                .filter(|seconds| (1..=MAX_SAFE_INT as u64).contains(seconds))
                .map(Duration::from_secs)
                .ok_or("slot timeout_seconds must be a positive integer")?,
        };
        if let Some(observations) = slots.get("observations") {
            let observations = observations
                .as_array()
                .ok_or("slot observations must be an array")?;
            let mut seen = BTreeSet::new();
            for name in observations {
                let name = name
                    .as_str()
                    .filter(|name| seen.insert(*name))
                    .ok_or("slot observations must hold distinct names")?;
                if !COMPONENTS.contains(&name) {
                    return Err(format!("unsupported observation {name:?}"));
                }
            }
        }
        Ok(Self {
            executable,
            arguments,
            env,
            output_files,
            timeout,
        })
    }
}

/// A `{"file": "<key>"}` or `{"artifact": "<key>"}` program element: an existing file in
/// `bindings.files` or `bindings.artifacts`.
fn program_binding(element: &Json, bindings: &Bindings) -> Result<PathBuf, String> {
    let shape = || "program elements must be strings, {\"file\": …}, or {\"artifact\": …}".into();
    let object = element
        .as_object()
        .filter(|object| object.len() == 1)
        .ok_or_else(shape)?;
    let (kind, value) = object.iter().next().ok_or_else(shape)?;
    let key = value
        .as_str()
        .filter(|key| !key.is_empty())
        .ok_or_else(shape)?;
    let resolved = match kind.as_str() {
        "file" => bindings
            .files
            .get(key)
            .ok_or_else(|| format!("unknown file binding {key:?}"))?,
        "artifact" => bindings
            .artifacts
            .get(key)
            .ok_or_else(|| format!("unknown artifact binding {key:?}"))?,
        _ => return Err(shape()),
    };
    if !resolved.is_file() {
        return Err(format!(
            "program {kind} binding {key:?} is not a file: {}",
            resolved.display()
        ));
    }
    Ok(resolved.clone())
}

pub(super) fn variable(name: &str, value: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
        return Err(format!("invalid environment variable {name:?}"));
    }
    Ok(())
}
