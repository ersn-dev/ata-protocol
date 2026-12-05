use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub(crate) fn terminate(child: &mut Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

use ata_types::json::{
    canonical_json, digest, parse_strict,
    serde_json::{Map, Value as Json},
};

pub(crate) type Fields = Map<String, Json>;

pub(crate) fn name(value: &str) -> bool {
    let mut bytes = value.bytes();
    let initial = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    bytes.next().is_some_and(initial) && bytes.all(|byte| initial(byte) || b"._-".contains(&byte))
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
            || extensions && key.strip_prefix("x-").is_some_and(name))
        {
            return Err(format!("unexpected member {key:?}"));
        }
    }
    Ok(object)
}

pub(crate) fn text<'a>(json: &'a Json, what: &str) -> Result<&'a str, String> {
    json.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{what} must be a nonempty string"))
}

pub(crate) fn path(json: &Json, what: &str) -> Result<PathBuf, String> {
    let path = text(json, what)?;
    if path.contains('\0') {
        return Err(format!("{what} cannot contain NUL"));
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

pub(crate) struct Argv {
    executable: String,
    arguments: Vec<String>,
}

impl Argv {
    pub(crate) fn read(json: &Json) -> Result<Self, String> {
        let (executable, arguments) = list(json, "command")?
            .split_first()
            .ok_or("command must have an executable")?;
        let executable = text(executable, "command executable")?.to_owned();
        let arguments = arguments
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or("command arguments must be strings")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if std::iter::once(&executable)
            .chain(&arguments)
            .any(|argument| argument.contains('\0'))
        {
            return Err("command cannot contain NUL".into());
        }
        Ok(Self {
            executable,
            arguments,
        })
    }

    pub(crate) fn command(&self, directory: &Path) -> Command {
        let executable = Path::new(&self.executable);
        let mut command = if executable.components().count() > 1 || self.executable.contains('/') {
            Command::new(directory.join(executable))
        } else {
            Command::new(executable)
        };
        command
            .args(&self.arguments)
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        command
    }

    pub(crate) fn file_paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.executable.as_str())
            .filter(|arg| arg.contains('/'))
            .chain(
                self.arguments.iter().map(String::as_str).filter(|arg| {
                    !arg.starts_with('-') && (arg.contains('/') || arg.ends_with(".py"))
                }),
            )
            .map(Path::new)
    }
}
