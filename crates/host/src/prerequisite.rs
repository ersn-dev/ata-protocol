//! A side's runtime prerequisites (`required_commands`, tool protocol §2.1): their validation,
//! their checks and the resolved executables the side's commands launch afterwards.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use ata_types::{json::serde_json::Value as Json, scenario::is_name};

use crate::{json, operation, process};

/// Deadline of one prerequisite check. Non-normative.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);
/// Raw stdout bound of one prerequisite check. Non-normative.
const MAX_CHECK_STDOUT: u64 = 64 * 1024;

/// Executables pinned by a side's checks: bare name to the resolved path its commands launch.
pub(crate) type Pins = BTreeMap<String, PathBuf>;

/// One side's declared `required_commands`, validated.
#[derive(Default)]
pub(crate) struct Prerequisites {
    checks: BTreeMap<String, Check>,
    /// The declared `required_commands` object, as written; `None` when absent.
    pub(crate) declared: Option<Json>,
}

struct Check {
    executable: String,
    arguments: Vec<String>,
    identity: Option<String>,
}

/// The outcome of a side's passed checks.
#[derive(Default)]
pub(crate) struct Checked {
    /// Each check's executable name to the path it resolved to.
    pub(crate) pins: Pins,
    /// Each prerequisite name to its stdout, one final LF or CRLF removed.
    pub(crate) stdout: BTreeMap<String, String>,
}

impl Prerequisites {
    /// Validate a `required_commands` member (manifest schema `requiredCommands`).
    pub(crate) fn read(value: Option<&Json>) -> Result<Self, String> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        let entries = value
            .as_object()
            .ok_or("required_commands must be an object")?;
        let mut checks = BTreeMap::new();
        for (name, entry) in entries {
            if !is_name(name) {
                return Err(format!("invalid prerequisite name {name:?}"));
            }
            let check =
                Check::read(entry).map_err(|err| format!("required_commands {name:?}: {err}"))?;
            checks.insert(name.clone(), check);
        }
        Ok(Self {
            checks,
            declared: Some(value.clone()),
        })
    }

    /// Whether the side declares no prerequisite.
    pub(crate) fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }

    /// Run every check in name order and stop at the first failure. `side` names the side in
    /// errors; each executable resolves on `search`, the side driver's search path, and runs in
    /// `directory` with the driver's `env`.
    pub(crate) fn check(
        &self,
        side: &str,
        directory: &Path,
        search: &OsStr,
        env: &BTreeMap<String, String>,
    ) -> Result<Checked, String> {
        let mut checked = Checked::default();
        for (name, check) in &self.checks {
            let (path, stdout) = check
                .run(directory, search, env)
                .map_err(|err| format!("{side} prerequisite {name:?}: {err}"))?;
            checked.pins.insert(check.executable.clone(), path);
            checked.stdout.insert(name.clone(), stdout);
        }
        Ok(checked)
    }
}

impl Check {
    fn read(entry: &Json) -> Result<Self, String> {
        let fields = json::fields(entry, &["check"], &["identity"], false)?;
        let argv = json::list(&fields["check"], "check")?
            .iter()
            .map(|arg| {
                arg.as_str()
                    .filter(|arg| !arg.contains('\0'))
                    .ok_or("check arguments must be strings without NUL")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (executable, arguments) = argv.split_first().ok_or("check must not be empty")?;
        let lower = executable.to_ascii_lowercase();
        if executable.is_empty()
            || executable.contains(['/', '\\'])
            || *executable == process::NAME
            || lower.ends_with(".bat")
            || lower.ends_with(".cmd")
        {
            return Err(format!(
                "check executable {executable:?} must be a bare command name other than {:?}",
                process::NAME
            ));
        }
        let identity = fields
            .get("identity")
            .map(|value| value.as_str().ok_or("identity must be a string"))
            .transpose()?;
        Ok(Self {
            executable: (*executable).to_owned(),
            arguments: arguments.iter().map(|arg| (*arg).to_owned()).collect(),
            identity: identity.map(str::to_owned),
        })
    }

    /// Resolve and run the check, returning the resolved path and the recorded stdout.
    fn run(
        &self,
        directory: &Path,
        search: &OsStr,
        env: &BTreeMap<String, String>,
    ) -> Result<(PathBuf, String), String> {
        let path = json::search_path(&self.executable, search)?;
        let mut command = Command::new(&path);
        command
            .args(&self.arguments)
            .current_dir(directory)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let output = operation::run(&mut command, "check", None, CHECK_TIMEOUT, MAX_CHECK_STDOUT)?;
        let mut stdout =
            String::from_utf8(output).map_err(|_| "check stdout is not valid UTF-8".to_owned())?;
        if stdout.ends_with('\n') {
            stdout.pop();
            if stdout.ends_with('\r') {
                stdout.pop();
            }
        }
        if let Some(identity) = &self.identity
            && stdout != *identity
        {
            return Err(format!(
                "check printed {stdout:?}, expected identity {identity:?}"
            ));
        }
        Ok((path, stdout))
    }
}
