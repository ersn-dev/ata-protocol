//! The `bindings` of an `initialize` request and the slots of both shipped drivers that say what is
//! in a run directory and which of its files are observed (data-model §2.7).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use ata_host::{folder::is_left_out, portable_path};
use ata_types::{json::serde_json::Value as Json, scenario::is_name};

/// The validated `bindings` object passed to `initialize`.
#[derive(Debug)]
pub(super) struct Bindings {
    pub(super) files: BTreeMap<String, PathBuf>,
    pub(super) artifacts: BTreeMap<String, PathBuf>,
    original_files: BTreeMap<String, PathBuf>,
    shared_files: BTreeMap<String, PathBuf>,
    pub(super) ignored_names: Vec<String>,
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

/// The strings of an array that holds nothing else.
pub(super) fn strings(array: &Json) -> Option<Vec<String>> {
    let items = array.as_array()?.iter();
    items.map(|item| item.as_str().map(str::to_owned)).collect()
}

/// The one member of an object like `{"file": "<key>"}`.
pub(super) fn binding_reference(element: &Json) -> Option<(&str, &str)> {
    let object = element.as_object().filter(|object| object.len() == 1)?;
    let (kind, key) = object.iter().next()?;
    let key = key.as_str().filter(|key| !key.is_empty())?;
    Some((kind, key))
}

/// The slot `run_files`: from paths in the run directory to the files and folders copied there.
pub(super) fn read_run_files(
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

/// The path of an executable or entry file that is one of the `run_files`, or in a folder that is.
/// `what` names its slot in errors.
pub(super) fn run_file(
    what: &str,
    path: &str,
    run_files: Option<&BTreeMap<PathBuf, PathBuf>>,
    ignored_names: &[String],
) -> Result<PathBuf, String> {
    let file = portable_path(path)
        .map_err(|_| format!("{what} run_file {path:?} is not a portable relative path"))?;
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
        Some(Ok(_)) => Err(format!("{what} run_file {path:?} is not a regular file")),
        _ => Err(format!(
            "{what} run_file {path:?} does not exist: run_files puts no such file in the run directory"
        )),
    }
}

/// The slot `output_files`: distinct paths in the run directory, as they are named and as native
/// paths.
pub(super) fn read_output_files(files: &Json) -> Result<Vec<(String, PathBuf)>, String> {
    let mut output_files = Vec::new();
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
    Ok(output_files)
}
