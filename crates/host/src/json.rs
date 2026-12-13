use std::{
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
}

enum Executable {
    /// A bare name, searched on `PATH`.
    Name(String),
    /// A bound file.
    File(PathBuf),
    /// The reserved executable `ata`: the host itself (tool protocol §2.4).
    Host,
}

pub(crate) struct Argv {
    executable: Executable,
    arguments: Vec<Argument>,
}

impl Argv {
    pub(crate) fn read<'a>(
        json: &Json,
        directory: &Path,
        files: impl Iterator<Item = &'a PathBuf> + Clone,
    ) -> Result<Self, String> {
        let (executable, arguments) = list(json, "command")?
            .split_first()
            .ok_or("command must have an executable")?;
        let executable = text(executable, "command executable")?;
        let has_slash = executable.contains('/');
        if !portable(executable, has_slash) || extension(Path::new(executable), &["bat", "cmd"]) {
            return Err(format!("invalid command executable {executable:?}"));
        }
        let bound = |path: &Path| files.clone().any(|file| file == path);
        let file_argument = |arg: &str, path: PathBuf| {
            if bound(&path) {
                Ok(path)
            } else {
                Err(format!("command path {arg:?} has no file binding"))
            }
        };
        let executable = if executable == crate::host_command::NAME {
            Executable::Host
        } else if has_slash {
            Executable::File(file_argument(
                executable,
                manifest_path(directory, executable)?,
            )?)
        } else {
            Executable::Name(executable.to_owned())
        };
        let arguments = arguments
            .iter()
            .map(|value| {
                let arg = value.as_str().ok_or("command arguments must be strings")?;
                if arg.contains('\0') {
                    return Err("command cannot contain NUL".into());
                }
                // A non-option argument with a path separator must name a bound file; a bare
                // argument is a file only when it equals a bound file's manifest-relative path.
                if !arg.starts_with('-') && arg.contains(['/', '\\']) {
                    return file_argument(arg, manifest_path(directory, arg)?).map(Argument::File);
                }
                if portable(arg, false)
                    && let Some(path) = files.clone().find(|path| {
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
    /// command names the host; `search` is never consulted for it.
    pub(crate) fn command(
        &self,
        directory: &Path,
        search: &OsStr,
        host: Option<&Path>,
    ) -> Result<Command, String> {
        let mut command = match &self.executable {
            Executable::Host => {
                let path = host.ok_or("host command without a host executable")?;
                if !path.is_file() {
                    return Err(format!("host executable {} is missing", path.display()));
                }
                Command::new(path)
            }
            Executable::File(path) if executable(path) => Command::new(path),
            Executable::File(path) => {
                return Err(format!(
                    "command executable {} is not executable",
                    path.display()
                ));
            }
            Executable::Name(name) => Command::new(search_path(name, search)?),
        };
        for argument in &self.arguments {
            match argument {
                Argument::Text(arg) => command.arg(arg),
                Argument::File(path) => {
                    if !path.is_file() {
                        return Err(format!("command file {} is missing", path.display()));
                    }
                    command.arg(path)
                }
            };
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

    use super::Argv;

    #[test]
    fn file_arguments_follow_path_shape_not_file_suffix() {
        let directory = Path::new("/tool");
        let unbound: [PathBuf; 0] = [];
        // A bare argument with a script suffix is ordinary text unless a file binds it.
        assert!(Argv::read(&json!(["run", "script.py"]), directory, unbound.iter()).is_ok());
        let err = Argv::read(&json!(["run", "lib/script.py"]), directory, unbound.iter())
            .err()
            .expect("unbound path argument");
        assert!(err.contains("has no file binding"), "{err}");
    }
}
