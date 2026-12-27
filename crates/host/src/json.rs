//! Strict manifest JSON: parsing, field validation and command argument resolution.

use std::{
    collections::BTreeSet,
    env::split_paths,
    ffi::OsStr,
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

use ata_types::{
    json::{
        canonical_json, digest, parse_strict,
        serde_json::{Map, Value as Json},
        validate_plain,
    },
    scenario::is_name,
};

use crate::prerequisite::Pins;

pub(crate) type Fields = Map<String, Json>;

pub(crate) fn is_extension_name(value: &str) -> bool {
    value.strip_prefix("x-").is_some_and(is_name)
}

pub(crate) fn is_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(crate) fn fields<'a>(
    json: &'a Json,
    required: &[&str],
    optional: &[&str],
    extensions: bool,
) -> Result<&'a Fields, String> {
    let object = json.as_object().ok_or("expected an object")?;
    for key in required {
        if !object.contains_key(*key) {
            return Err(format!("missing member {key:?}"));
        }
    }
    for key in object.keys() {
        if !(required.contains(&key.as_str())
            || optional.contains(&key.as_str())
            || extensions && is_extension_name(key))
        {
            return Err(format!("unexpected member {key:?}"));
        }
    }
    Ok(object)
}

pub(crate) fn validate_extensions(fields: &Fields) -> Result<(), String> {
    for (key, value) in fields {
        if key.starts_with("x-") {
            validate_plain(value)?;
        }
    }
    Ok(())
}

pub(crate) fn text<'a>(json: &'a Json, what: &str) -> Result<&'a str, String> {
    json.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{what} must be a nonempty string"))
}

fn portable(path: &str, parent: bool) -> bool {
    !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | ".") && (parent || segment != ".."))
}

pub(crate) fn manifest_path(directory: &Path, path: &str) -> Result<PathBuf, String> {
    if !portable(path, true) {
        return Err(format!("invalid portable manifest path {path:?}"));
    }
    let mut resolved = directory.to_owned();
    for segment in path.split('/') {
        if segment == ".." {
            match resolved.components().next_back() {
                Some(Component::Normal(_)) => {
                    resolved.pop();
                }
                Some(Component::RootDir) => {}
                _ => resolved.push(".."),
            }
        } else {
            resolved.push(segment);
        }
    }
    Ok(resolved)
}

pub(crate) fn reply_path(path: &str) -> Result<PathBuf, String> {
    if !portable(path, false) {
        return Err(format!("invalid portable reply path {path:?}"));
    }
    Ok(PathBuf::from(path))
}

pub(crate) fn list<'a>(json: &'a Json, what: &str) -> Result<&'a [Json], String> {
    json.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{what} must be an array"))
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|err| format!("{}: {err}", path.display()))
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Json, String> {
    let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
    parse_strict(text).map_err(|err| err.to_string())
}

pub(crate) fn json_digest(json: &Json) -> Result<String, String> {
    canonical_json(json).map(digest)
}

enum Argument {
    Text(String),
    File(PathBuf),
    /// A prepared artifact by key, resolved after `prepare`.
    Artifact(String),
}

enum Executable {
    /// A bare name, searched on `PATH`.
    Name(String),
    /// A bound file.
    File(PathBuf),
    /// A prepared artifact by key, launched directly (target driver only).
    Artifact(String),
    /// The reserved executable `ata`: the host itself (tool protocol §2.4).
    Host,
}

/// What a command may name (tool protocol §2.4): its component's bound files, by key or by
/// manifest path, and, for the target driver, its input artifacts by key.
pub(crate) struct Scope<'a> {
    /// File bindings the command may reference as `{"file": key}` or spell as a path.
    pub(crate) files: Vec<(&'a str, &'a PathBuf)>,
    /// Further bound paths the command may spell but not reference (an operation's lock files).
    pub(crate) paths: Vec<&'a PathBuf>,
    /// Input artifact keys the command may reference as `{"artifact": key}`; `None` where no
    /// prepared artifact can be referenced (everything but the target driver).
    pub(crate) artifacts: Option<&'a BTreeSet<String>>,
}

impl Scope<'_> {
    fn bound(&self, path: &Path) -> bool {
        self.paths().any(|file| file == path)
    }

    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.files
            .iter()
            .map(|(_, path)| *path)
            .chain(self.paths.iter().copied())
    }

    fn file(&self, key: &str) -> Result<PathBuf, String> {
        self.files
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, path)| (*path).clone())
            .ok_or_else(|| format!("command file reference {key:?} names no file of this command"))
    }

    fn artifact(&self, key: &str) -> Result<String, String> {
        match self.artifacts {
            None => Err(format!(
                "command artifact reference {key:?}: only the target driver can reference a prepared artifact"
            )),
            Some(artifacts) if artifacts.contains(key) => Ok(key.to_owned()),
            Some(_) => Err(format!(
                "command artifact reference {key:?} names no input artifact of this driver"
            )),
        }
    }
}

/// An argv element `{"file": key}` or `{"artifact": key}`.
enum Reference<'a> {
    File(&'a str),
    Artifact(&'a str),
}

fn reference(value: &Json) -> Result<Reference<'_>, String> {
    let shape = || "a command reference is exactly {\"file\": key} or {\"artifact\": key}".into();
    let object = value.as_object().filter(|object| object.len() == 1);
    let (kind, key) = object.and_then(|o| o.iter().next()).ok_or_else(shape)?;
    let key = key.as_str().filter(|key| is_name(key)).ok_or_else(shape)?;
    match kind.as_str() {
        "file" => Ok(Reference::File(key)),
        "artifact" => Ok(Reference::Artifact(key)),
        _ => Err(shape()),
    }
}

pub(crate) struct Argv {
    executable: Executable,
    arguments: Vec<Argument>,
}

impl Argv {
    /// Whether this is the host command with exactly these arguments.
    pub(crate) fn is_host_command(&self, words: &[&str]) -> bool {
        self.names_host()
            && self.arguments.len() == words.len()
            && self
                .arguments
                .iter()
                .zip(words)
                .all(|(argument, word)| matches!(argument, Argument::Text(text) if text == word))
    }

    pub(crate) fn read(json: &Json, directory: &Path, scope: &Scope<'_>) -> Result<Self, String> {
        let (executable, arguments) = list(json, "command")?
            .split_first()
            .ok_or("command must have an executable")?;
        let file_argument = |arg: &str, path: PathBuf| {
            if scope.bound(&path) {
                Ok(path)
            } else {
                Err(format!("command path {arg:?} has no file binding"))
            }
        };
        let launchable = |path: PathBuf| {
            if extension(&path, &["bat", "cmd"]) {
                Err(format!("invalid command executable {}", path.display()))
            } else {
                Ok(Executable::File(path))
            }
        };
        let executable = if executable.is_object() {
            match reference(executable)? {
                Reference::File(key) => launchable(scope.file(key)?)?,
                Reference::Artifact(key) => Executable::Artifact(scope.artifact(key)?),
            }
        } else {
            let executable = text(executable, "command executable")?;
            let has_slash = executable.contains('/');
            if !portable(executable, has_slash) || extension(Path::new(executable), &["bat", "cmd"])
            {
                return Err(format!("invalid command executable {executable:?}"));
            }
            if executable == crate::process::NAME {
                Executable::Host
            } else if has_slash {
                Executable::File(file_argument(
                    executable,
                    manifest_path(directory, executable)?,
                )?)
            } else {
                Executable::Name(executable.to_owned())
            }
        };
        let arguments = arguments
            .iter()
            .map(|value| {
                if value.is_object() {
                    return match reference(value)? {
                        Reference::File(key) => scope.file(key).map(Argument::File),
                        Reference::Artifact(key) => scope.artifact(key).map(Argument::Artifact),
                    };
                }
                let arg = value
                    .as_str()
                    .ok_or("command arguments must be strings or references")?;
                if arg.contains('\0') {
                    return Err("command cannot contain NUL".into());
                }
                // A non-option argument with a path separator must name a bound file; a bare
                // argument is a file only when it equals a bound file's manifest-relative path.
                if !arg.starts_with('-') && arg.contains(['/', '\\']) {
                    return file_argument(arg, manifest_path(directory, arg)?).map(Argument::File);
                }
                if portable(arg, false)
                    && let Some(path) = scope.paths().find(|path| {
                        path.strip_prefix(directory)
                            .is_ok_and(|relative| relative == Path::new(arg))
                    })
                {
                    return Ok(Argument::File(path.clone()));
                }
                Ok(Argument::Text(arg.to_owned()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            executable,
            arguments,
        })
    }

    /// Whether the executable is the host itself.
    pub(crate) fn names_host(&self) -> bool {
        matches!(self.executable, Executable::Host)
    }

    /// The process for this command. `host` is the host executable, required only when the
    /// command names the host; `search` is never consulted for it. `artifacts` maps input
    /// artifact keys to their resolved paths (`bindings.artifacts`), required only when the
    /// command references a prepared artifact. A bare executable name `pins` maps (its side's
    /// checked prerequisites, tool protocol §2.1) launches the pinned path instead of searching.
    pub(crate) fn command(
        &self,
        directory: &Path,
        search: &OsStr,
        host: Option<&Path>,
        artifacts: Option<&Fields>,
        pins: &Pins,
    ) -> Result<Command, String> {
        let artifact = |key: &str| {
            artifacts
                .and_then(|artifacts| artifacts.get(key))
                .and_then(Json::as_str)
                .map(PathBuf::from)
                .ok_or_else(|| format!("command artifact {key:?} is not resolved"))
        };
        let launch = |path: PathBuf| {
            if path.is_dir() {
                Err(format!("command executable {} is a folder", path.display()))
            } else if executable(&path) && !extension(&path, &["bat", "cmd"]) {
                Ok(Command::new(path))
            } else {
                Err(format!(
                    "command executable {} is not executable",
                    path.display()
                ))
            }
        };
        let mut command = match &self.executable {
            Executable::Host => {
                let path = host.ok_or("host command without a host executable")?;
                if !path.is_file() {
                    return Err(format!("host executable {} is missing", path.display()));
                }
                Command::new(path)
            }
            Executable::File(path) => launch(path.clone())?,
            Executable::Artifact(key) => launch(artifact(key)?)?,
            Executable::Name(name) => match pins.get(name) {
                Some(path) => Command::new(path),
                None => Command::new(search_path(name, search)?),
            },
        };
        for argument in &self.arguments {
            let path = match argument {
                Argument::Text(arg) => {
                    command.arg(arg);
                    continue;
                }
                Argument::File(path) => path.clone(),
                Argument::Artifact(key) => artifact(key)?,
            };
            if path.is_dir() {
                return Err(format!("command file {} is a folder", path.display()));
            }
            if !path.is_file() {
                return Err(format!("command file {} is missing", path.display()));
            }
            command.arg(path);
        }
        command
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        Ok(command)
    }
}

fn extension(path: &Path, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| allowed.iter().any(|name| ext.eq_ignore_ascii_case(name)))
}

pub(crate) fn search_path(name: &str, search: &OsStr) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let candidates = [
        name.to_owned(),
        format!("{name}.exe"),
        format!("{name}.com"),
    ];
    #[cfg(not(windows))]
    let candidates = [name];
    split_paths(search)
        .filter(|directory| directory.is_absolute())
        .flat_map(|dir| candidates.iter().map(move |name| dir.join(name)))
        .find(|path| executable(path))
        .ok_or_else(|| format!("command executable {name:?} is not on PATH"))
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    extension(path, &["exe", "com"]) && path.is_file()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use ata_types::json::serde_json::json;

    use super::{Argv, Scope};

    #[test]
    fn file_arguments_follow_path_shape_not_file_suffix() {
        let directory = Path::new("/tool");
        let unbound = Scope {
            files: Vec::new(),
            paths: Vec::new(),
            artifacts: None,
        };
        // A bare argument with a script suffix is ordinary text unless a file binds it.
        assert!(Argv::read(&json!(["run", "script.py"]), directory, &unbound).is_ok());
        let err = Argv::read(&json!(["run", "lib/script.py"]), directory, &unbound)
            .err()
            .expect("unbound path argument");
        assert!(err.contains("has no file binding"), "{err}");
    }

    #[test]
    fn references_name_only_what_the_command_binds() {
        let directory = Path::new("/tool");
        let driver = PathBuf::from("/tool/vendor/driver.py");
        let lock = PathBuf::from("/tool/deps.lock");
        let artifacts = ["driver".to_owned()].into();
        let scope = |artifacts| Scope {
            files: vec![("driver", &driver)],
            paths: vec![&lock],
            artifacts,
        };
        let read = |command, artifacts| {
            Argv::read(&command, directory, &scope(artifacts))
                .map(drop)
                .err()
                .unwrap_or_default()
        };
        assert_eq!(read(json!(["python3", {"file": "driver"}]), None), "");
        assert_eq!(
            read(json!([{"artifact": "driver"}, "-v"]), Some(&artifacts)),
            ""
        );
        for (command, artifacts, expected) in [
            (json!(["python3", {"file": "deps"}]), None, "names no file"),
            (json!([{"file": "other"}]), None, "names no file"),
            (
                json!([{"artifact": "driver"}]),
                None,
                "only the target driver",
            ),
            (
                json!(["run", {"artifact": "lib"}]),
                Some(&artifacts),
                "names no input artifact",
            ),
            (
                json!([{"file": "driver", "artifact": "driver"}]),
                None,
                "exactly",
            ),
            (json!([{"path": "driver"}]), None, "exactly"),
            (json!([{"file": "Driver"}]), None, "exactly"),
            (json!(["run", 1]), None, "must be strings or references"),
        ] {
            let err = read(command.clone(), artifacts);
            assert!(err.contains(expected), "{command}: {err}");
        }
    }
}
