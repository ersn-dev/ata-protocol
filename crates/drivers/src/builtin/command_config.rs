//! The bindings and slots of the `command` driver, read once at `initialize` (data-model §2.7).

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ata_host::{STRIPPED_ENV, folder::is_left_out, portable_path};
use ata_types::{
    json::serde_json::{Map, Value as Json},
    scenario::is_name,
};

use crate::rpc::{MAX_SAFE_INT, plain_extension};

/// The components that the driver can observe.
pub(super) const COMPONENTS: [&str; 5] =
    ["stdout", "stderr", "exit_code", "files", "changed_files"];
const SLOTS: [&str; 7] = [
    "program",
    "run_files",
    "pass_env",
    "env",
    "output_files",
    "timeout_seconds",
    "observations",
];
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// The validated `bindings` object passed to `initialize`.
#[derive(Debug)]
pub(super) struct Bindings {
    files: BTreeMap<String, PathBuf>,
    artifacts: BTreeMap<String, PathBuf>,
    original_files: BTreeMap<String, PathBuf>,
    shared_files: BTreeMap<String, PathBuf>,
    ignored_names: Vec<String>,
}

impl Bindings {
    pub(super) fn read(bindings: Option<&Json>) -> Result<Self, String> {
        let bindings = bindings
            .and_then(Json::as_object)
            .ok_or("bindings must be an object")?;
        const REQUIRED: [&str; 3] = ["files", "lock_files", "artifacts"];
        const OPTIONAL: [&str; 3] = ["original_files", "shared_files", "ignored_names"];
        let known =
            |key: &String| REQUIRED.contains(&key.as_str()) || OPTIONAL.contains(&key.as_str());
        if !REQUIRED.iter().all(|key| bindings.contains_key(*key)) || !bindings.keys().all(known) {
            return Err(
                "bindings must be {files, lock_files, artifacts}, with original_files, shared_files and ignored_names where declared"
                    .into(),
            );
        }
        let read_map = |section: &str| -> Result<BTreeMap<String, PathBuf>, String> {
            let Some(entries) = bindings.get(section) else {
                return Ok(BTreeMap::new());
            };
            let entries = entries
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
        let ignored_names = match bindings.get("ignored_names") {
            None => Vec::new(),
            Some(names) => strings(names).ok_or("bindings.ignored_names must hold strings")?,
        };
        read_map("lock_files")?;
        Ok(Self {
            files: read_map("files")?,
            artifacts: read_map("artifacts")?,
            original_files: read_map("original_files")?,
            shared_files: read_map("shared_files")?,
            ignored_names,
        })
    }
}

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
                        run_file(path, run_files.as_ref(), &bindings.ignored_names)?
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
                let path = portable_path(file)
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
            run_files,
            ignored_names: bindings.ignored_names,
            env,
            output_files,
            timeout,
        })
    }
}

/// The strings of an array that holds nothing else.
fn strings(array: &Json) -> Option<Vec<String>> {
    let items = array.as_array()?.iter();
    items.map(|item| item.as_str().map(str::to_owned)).collect()
}

/// The one member of an object like `{"file": "<key>"}`.
fn binding_reference(element: &Json) -> Option<(&str, &str)> {
    let object = element.as_object().filter(|object| object.len() == 1)?;
    let (kind, key) = object.iter().next()?;
    let key = key.as_str().filter(|key| !key.is_empty())?;
    Some((kind, key))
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

/// The slot `run_files`: from paths in the run directory to the files and folders copied there.
fn read_run_files(
    run_files: &Json,
    bindings: &Bindings,
) -> Result<BTreeMap<PathBuf, PathBuf>, String> {
    let mut read = BTreeMap::new();
    for (path, reference) in run_files
        .as_object()
        .ok_or("slot run_files must be an object")?
    {
        let to = portable_path(path)
            .map_err(|_| format!("run_files path {path:?} is not a portable relative path"))?;
        let (kind, key, map) = match binding_reference(reference) {
            Some(("original_file", key)) => ("original_file", key, &bindings.original_files),
            Some(("shared_file", key)) => ("shared_file", key, &bindings.shared_files),
            Some(("artifact", key)) => ("artifact", key, &bindings.artifacts),
            Some(("file", key)) => ("file", key, &bindings.files),
            _ => {
                return Err(format!(
                    "run_files {path:?} must be {{\"original_file\": …}}, {{\"shared_file\": …}}, {{\"artifact\": …}} or {{\"file\": …}}"
                ));
            }
        };
        let bound = map
            .get(key)
            .ok_or_else(|| format!("run_files {path:?}: unknown {kind} binding {key:?}"))?;
        let failed = |err| format!("run_files {path:?}: {}: {err}", bound.display());
        // Whether a link leads into the folder is told from its resolved path.
        let from = bound.canonicalize().map_err(failed)?;
        let metadata = from.metadata().map_err(failed)?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(format!(
                "run_files {path:?}: {} is neither a file nor a folder",
                bound.display()
            ));
        }
        read.insert(to, from);
    }
    // In this order, what is inside a path comes right after it.
    let mut pairs = read.keys().zip(read.keys().skip(1));
    if let Some((path, inner)) = pairs.find(|(path, inner)| inner.starts_with(path)) {
        return Err(format!(
            "run_files paths overlap: {} is inside {}",
            inner.display(),
            path.display()
        ));
    }
    Ok(read)
}

/// The path of a program that is one of the `run_files`, or in a folder that is.
fn run_file(
    path: &str,
    run_files: Option<&BTreeMap<PathBuf, PathBuf>>,
    ignored_names: &[String],
) -> Result<PathBuf, String> {
    let file = portable_path(path)
        .map_err(|_| format!("program run_file {path:?} is not a portable relative path"))?;
    let source = run_files.into_iter().flatten().find_map(|(to, from)| {
        let inner = file.strip_prefix(to).ok()?;
        let is_copied = !inner.iter().any(|name| is_left_out(name, ignored_names));
        // Added part by part: an empty path would add a separator.
        is_copied.then(|| {
            inner
                .iter()
                .fold(from.clone(), |path, name| path.join(name))
        })
    });
    match source.map(|source| source.metadata()) {
        Some(Ok(metadata)) if metadata.is_file() => Ok(file),
        Some(Ok(_)) => Err(format!("program run_file {path:?} is not a regular file")),
        _ => Err(format!(
            "program run_file {path:?} does not exist: run_files puts no such file in the run directory"
        )),
    }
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
