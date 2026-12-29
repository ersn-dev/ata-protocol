//! The slots of the `command` driver, read once at `initialize` (data-model §2.7).

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    path::PathBuf,
    process::Command,
    time::Duration,
};

use ata_host::{DEFAULT_MEMORY_MB, STRIPPED_ENV};
use ata_types::json::serde_json::{Map, Value as Json};

use super::bindings::{
    Bindings, binding_reference, read_output_files, read_run_files, run_file, strings,
};
use crate::rpc::{MAX_SAFE_INT, plain_extension};

/// The components that the driver can observe.
pub(super) const COMPONENTS: [&str; 5] =
    ["stdout", "stderr", "exit_code", "files", "changed_files"];
const SLOTS: [&str; 8] = [
    "program",
    "run_files",
    "pass_env",
    "env",
    "output_files",
    "timeout_seconds",
    "memory_mb",
    "observations",
];
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// The driver's slots, read once at `initialize`.
#[derive(Debug)]
pub(super) struct Config {
    /// An absolute path, or the path of a file in the run directory.
    pub(super) executable: PathBuf,
    pub(super) arguments: Vec<OsString>,
    /// The file or folder that is copied to each path in the run directory. `None` for a program
    /// that needs no files.
    pub(super) run_files: Option<BTreeMap<PathBuf, PathBuf>>,
    /// What is not copied, wherever it is in a folder.
    pub(super) ignored_names: Vec<String>,
    /// The variables for every step: those of `pass_env` that are set, and those of `env`.
    pub(super) env: BTreeMap<String, OsString>,
    pub(super) output_files: Vec<(String, PathBuf)>,
    pub(super) timeout: Duration,
    pub(super) memory_mb: u64,
}

impl Config {
    pub(super) fn read(slots: &Map<String, Json>, bindings: Bindings) -> Result<Self, String> {
        for (key, value) in slots {
            if !SLOTS.contains(&key.as_str()) && !plain_extension(key, value, "slot")? {
                return Err(format!("unknown slot {key:?}"));
            }
        }
        let run_files = match slots.get("run_files") {
            None => None,
            Some(run_files) => Some(read_run_files(run_files, &bindings)?),
        };
        let program = slots
            .get("program")
            .and_then(Json::as_array)
            .filter(|program| !program.is_empty())
            .ok_or("slot program must be a nonempty array")?;
        let executable = match &program[0] {
            Json::String(name) if name.contains(['/', '\\']) => {
                return Err(format!(
                    "program executable {name:?} is a path: name it as {{\"file\": …}}, {{\"artifact\": …}} or {{\"run_file\": …}}"
                ));
            }
            Json::String(name) if name.is_empty() || name.contains('\0') => {
                return Err("program executable must be a bare name or a binding reference".into());
            }
            Json::String(name) => {
                ata_host::search_path(name, &env::var_os("PATH").unwrap_or_default())?
            }
            element => {
                let path = match binding_reference(element) {
                    Some(("run_file", path)) => {
                        let ignored_names = &bindings.ignored_names;
                        run_file("program", path, run_files.as_ref(), ignored_names)?
                    }
                    _ => program_binding(element, &bindings)?,
                };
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
                element => program_binding(element, &bindings).map(PathBuf::into_os_string),
            })
            .collect::<Result<_, _>>()?;
        let mut env = BTreeMap::new();
        if let Some(vars) = slots.get("env") {
            for (key, value) in vars.as_object().ok_or("slot env must be an object")? {
                let value = value.as_str().ok_or("slot env values must be strings")?;
                variable(key, value)?;
                env.insert(key.clone(), value.into());
            }
        }
        if let Some(names) = slots.get("pass_env") {
            env.extend(passed_variables(names, &env)?);
        }
        let output_files = match slots.get("output_files") {
            None => Vec::new(),
            Some(files) => read_output_files(files)?,
        };
        let timeout = match slots.get("timeout_seconds") {
            None => DEFAULT_TIMEOUT,
            Some(seconds) => seconds
                .as_u64()
                .filter(|seconds| (1..=MAX_SAFE_INT as u64).contains(seconds))
                .map(Duration::from_secs)
                .ok_or("slot timeout_seconds must be a positive integer")?,
        };
        let memory_mb = match slots.get("memory_mb") {
            None => DEFAULT_MEMORY_MB,
            Some(mb) => mb
                .as_u64()
                .filter(|mb| *mb <= MAX_SAFE_INT as u64)
                .ok_or("slot memory_mb must be a non-negative integer")?,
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
            run_files,
            ignored_names: bindings.ignored_names,
            env,
            output_files,
            timeout,
            memory_mb,
        })
    }
}

/// A `{"file": "<key>"}` or `{"artifact": "<key>"}` program element: an existing file in
/// `bindings.files` or `bindings.artifacts`.
fn program_binding(element: &Json, bindings: &Bindings) -> Result<PathBuf, String> {
    let (kind, key, map) = match binding_reference(element) {
        Some(("file", key)) => ("file", key, &bindings.files),
        Some(("artifact", key)) => ("artifact", key, &bindings.artifacts),
        Some(("run_file", _)) => {
            return Err(
                "only the first of the program elements can be a {\"run_file\": …}: the program starts in the run directory, so name the file by its path there"
                    .into(),
            );
        }
        _ => {
            return Err(
                "program elements must be strings, {\"file\": …}, or {\"artifact\": …}, and the first one may be {\"run_file\": …}".into(),
            );
        }
    };
    let resolved = map
        .get(key)
        .ok_or_else(|| format!("unknown {kind} binding {key:?}"))?;
    if !resolved.is_file() {
        return Err(format!(
            "program {kind} binding {key:?} is not a file: {}",
            resolved.display()
        ));
    }
    Ok(resolved.clone())
}

/// The variables in the slot `pass_env` that the driver itself has. `env` are those that the
/// configuration sets.
fn passed_variables(
    names: &Json,
    env: &BTreeMap<String, OsString>,
) -> Result<Vec<(String, OsString)>, String> {
    let names = strings(names).ok_or("slot pass_env must be an array of variable names")?;
    for (index, name) in names.iter().enumerate() {
        variable(name, "")?;
        // In any case, as in the manifest: one configuration is valid on every platform.
        if STRIPPED_ENV.iter().any(|no| name.eq_ignore_ascii_case(no)) {
            return Err(format!(
                "pass_env cannot name {name:?}, which ATA keeps from every program"
            ));
        }
        if names[..index].iter().any(|other| is_same(name, other)) {
            return Err(format!("pass_env names {name:?} more than once"));
        }
        if env.keys().any(|other| is_same(name, other)) {
            return Err(format!("both pass_env and env name {name:?}"));
        }
    }
    let values = names.into_iter().filter_map(|name| {
        let value = env::var_os(&name)?;
        Some((name, value))
    });
    Ok(values.collect())
}

/// Whether the platform takes two names for the same variable. Windows does not tell letters by
/// their case, and the process builder knows its rule for all of them.
fn is_same(name: &str, other: &str) -> bool {
    let mut command = Command::new("");
    command.env(name, "").env(other, "");
    command.get_envs().count() == 1
}

/// Refuse a variable that no process can have.
pub(super) fn variable(name: &str, value: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
        return Err(format!("invalid environment variable {name:?}"));
    }
    Ok(())
}
