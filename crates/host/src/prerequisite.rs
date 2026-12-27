//! A side's runtime prerequisites (`required_commands`, tool protocol §2.1): their validation,
//! their checks and the resolved executables the side's commands launch afterwards.

use std::{
    cmp::Ordering,
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::Duration,
};

use ata_types::{json::serde_json::Value as Json, scenario::is_name, sides::PrerequisiteResult};
use regex::Regex;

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
    pattern: Option<Regex>,
    version: Option<Range>,
}

/// A `version` rule: comparators that must all hold, with the range as declared.
#[derive(Debug)]
struct Range {
    declared: String,
    comparators: Vec<(Op, Version)>,
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Ge,
    Gt,
    Le,
    Lt,
    Eq,
}

/// A dotted decimal version `N(.N)*`; components hold their digits without leading zeros.
#[derive(Debug)]
struct Version(Vec<String>);

/// The version a `version` rule checks when its pattern names no `version` group.
static FIRST_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9]+(?:\.[0-9]+)+").expect("valid regex"));

/// The outcome of a side's passed checks.
#[derive(Default)]
pub(crate) struct Checked {
    /// Each check's executable name to the path it resolved to.
    pub(crate) pins: Pins,
    /// Each prerequisite name to its result: its stdout, one final LF or CRLF removed, and
    /// whether a `version` or `pattern` rule accepted it.
    pub(crate) results: BTreeMap<String, PrerequisiteResult>,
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
            let ruled = check.pattern.is_some() || check.version.is_some();
            checked
                .results
                .insert(name.clone(), PrerequisiteResult { stdout, ruled });
        }
        Ok(checked)
    }
}

impl Check {
    fn read(entry: &Json) -> Result<Self, String> {
        let fields = json::fields(
            entry,
            &["check"],
            &["identity", "version", "pattern"],
            false,
        )?;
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
        let string = |member: &str| {
            fields
                .get(member)
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| format!("{member} must be a string"))
                })
                .transpose()
        };
        let identity = string("identity")?;
        let version = string("version")?.map(Range::parse).transpose()?;
        let pattern = string("pattern")?
            .map(|pattern| {
                if pattern.is_empty() {
                    return Err("pattern must not be empty".to_owned());
                }
                Regex::new(pattern).map_err(|err| format!("invalid pattern {pattern:?}: {err}"))
            })
            .transpose()?;
        if identity.is_some() && (version.is_some() || pattern.is_some()) {
            return Err("identity must not be combined with version or pattern".into());
        }
        Ok(Self {
            executable: (*executable).to_owned(),
            arguments: arguments.iter().map(|arg| (*arg).to_owned()).collect(),
            identity: identity.map(str::to_owned),
            pattern,
            version,
        })
    }

    /// Whether `stdout`, one final line ending removed, satisfies the declared rules.
    fn accepts(&self, stdout: &str) -> Result<(), String> {
        if let Some(identity) = &self.identity
            && stdout != identity
        {
            return Err(format!(
                "check printed {stdout:?}, expected identity {identity:?}"
            ));
        }
        if self.pattern.is_none() && self.version.is_none() {
            return Ok(());
        }
        let text = stdout.replace("\r\n", "\n");
        let captures =
            match &self.pattern {
                Some(pattern) => Some(pattern.captures(&text).ok_or_else(|| {
                    format!("stdout does not match pattern {:?}", pattern.as_str())
                })?),
                None => None,
            };
        let Some(range) = &self.version else {
            return Ok(());
        };
        let group = self
            .pattern
            .as_ref()
            .is_some_and(|pattern| pattern.capture_names().flatten().any(|n| n == "version"));
        let found = if group {
            captures
                .as_ref()
                .and_then(|captures| captures.name("version"))
                .ok_or("pattern group \"version\" did not participate in the match")?
                .as_str()
        } else {
            FIRST_VERSION
                .find(&text)
                .ok_or("no version in stdout")?
                .as_str()
        };
        let version = Version::parse(found)
            .ok_or_else(|| format!("pattern group \"version\" captured {found:?}, not N(.N)*"))?;
        if range.contains(&version) {
            Ok(())
        } else {
            Err(format!(
                "version {found} does not satisfy {:?}",
                range.declared
            ))
        }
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
            .stderr(Stdio::piped());
        let output = operation::run(
            &mut command,
            "check",
            None,
            CHECK_TIMEOUT,
            MAX_CHECK_STDOUT,
            Ok,
        )?;
        let mut stdout =
            String::from_utf8(output).map_err(|_| "check stdout is not valid UTF-8".to_owned())?;
        if stdout.ends_with('\n') {
            stdout.pop();
            if stdout.ends_with('\r') {
                stdout.pop();
            }
        }
        self.accepts(&stdout)?;
        Ok((path, stdout))
    }
}

impl Range {
    /// Parse comparators `<op><N(.N)*>` separated by single spaces.
    fn parse(declared: &str) -> Result<Self, String> {
        declared
            .split(' ')
            .map(|comparator| {
                let (op, version) = [
                    (">=", Op::Ge),
                    ("<=", Op::Le),
                    (">", Op::Gt),
                    ("<", Op::Lt),
                    ("=", Op::Eq),
                ]
                .into_iter()
                .find_map(|(prefix, op)| Some((op, comparator.strip_prefix(prefix)?)))?;
                Some((op, Version::parse(version)?))
            })
            .collect::<Option<_>>()
            .map(|comparators| Self {
                declared: declared.to_owned(),
                comparators,
            })
            .ok_or_else(|| {
                format!(
                    "invalid version range {declared:?}: expected comparators \
                     (>=, >, <=, <, = followed by N(.N)*) separated by single spaces"
                )
            })
    }

    fn contains(&self, version: &Version) -> bool {
        self.comparators.iter().all(|(op, bound)| {
            let order = version.compare(bound);
            match op {
                Op::Ge => order.is_ge(),
                Op::Gt => order.is_gt(),
                Op::Le => order.is_le(),
                Op::Lt => order.is_lt(),
                Op::Eq => order.is_eq(),
            }
        })
    }
}

impl Version {
    fn parse(text: &str) -> Option<Self> {
        text.split('.')
            .map(|component| {
                (!component.is_empty() && component.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| component.trim_start_matches('0').to_owned())
            })
            .collect::<Option<_>>()
            .map(Self)
    }

    /// Numeric order, component by component; missing components count as 0.
    fn compare(&self, other: &Self) -> Ordering {
        let length = self.0.len().max(other.0.len());
        (0..length)
            .map(|index| {
                let a = self.0.get(index).map_or("", String::as_str);
                let b = other.0.get(index).map_or("", String::as_str);
                a.len().cmp(&b.len()).then_with(|| a.cmp(b))
            })
            .find(|order| order.is_ne())
            .unwrap_or(Ordering::Equal)
    }
}

#[cfg(test)]
mod tests {
    use ata_types::json::serde_json::json;

    use super::{Check, Range, Version};

    fn holds(range: &str, version: &str) -> bool {
        Range::parse(range)
            .unwrap()
            .contains(&Version::parse(version).unwrap())
    }

    fn check(rules: &ata_types::json::serde_json::Value) -> Check {
        let mut entry = json!({"check": ["tool"]});
        for (member, value) in rules.as_object().unwrap() {
            entry[member] = value.clone();
        }
        Check::read(&entry).unwrap()
    }

    #[test]
    fn ranges_compare_numerically_with_missing_components_as_zero() {
        assert!(holds(">=3.11", "3.11"));
        assert!(holds(">=3.11", "3.11.0"));
        assert!(!holds(">=3.11", "3.10.9"));
        assert!(holds(">=3.11", "3.12"));
        assert!(holds(">=3.9", "3.11"));
        assert!(holds("=3.11", "3.11.0.0"));
        assert!(!holds(">3.11", "3.11.0"));
        assert!(holds(">=20 <23", "22.24.0"));
        assert!(!holds(">=20 <23", "23.0"));
        assert!(!holds(">=20 <23", "19.9"));
        assert!(holds("=1.100.1", "1.100.1"));
        assert!(!holds("=1.100.1", "1.10.1"));
        assert!(holds("<=1.100.1", "01.099.9"));
        assert!(holds(">17.0.21 <17.0.21.2", "17.0.21.1"));
        assert!(!holds(">17.0.21.1", "17.0.21.1"));
    }

    #[test]
    fn range_syntax_is_strict() {
        for range in [
            "", ">=", ">=3.x", "=>3", ">=3  <4", " >=3", ">=3 ", "3", "~3", ">=3.", ">=.3", ">=+3",
            ">=-3", "==3", ">= 3", ">=3,<4", ">=٣",
        ] {
            assert!(Range::parse(range).is_err(), "{range:?}");
        }
    }

    #[test]
    fn the_first_dotted_version_is_checked_without_a_version_group() {
        for (stdout, version) in [
            ("v24.20.0", "24.20.0"),
            ("go version go1.26.12 linux/amd64", "1.26.12"),
            ("cargo 1.100.1 (3acc79c0c 2026-11-05)", "1.100.1"),
            ("git version 2.56.1.windows.2", "2.56.1"),
            ("gcc (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0", "13.3.0"),
            ("openjdk 17.0.21.1 2026-11-17", "17.0.21.1"),
        ] {
            let exact = check(&json!({"version": format!("={version}")}));
            assert_eq!(exact.accepts(stdout), Ok(()), "{stdout}");
            let above = check(&json!({"version": format!(">{version}")}));
            assert_eq!(
                above.accepts(stdout),
                Err(format!("version {version} does not satisfy \">{version}\"")),
            );
        }
        assert_eq!(
            check(&json!({"version": ">=1"})).accepts("tool 7"),
            Err("no version in stdout".into())
        );
    }

    #[test]
    fn a_version_group_picks_the_checked_version() {
        let gcc = check(&json!({
            "pattern": r"(?m)^gcc .* (?<version>\d+\.\d+\.\d+)$",
            "version": ">=13",
        }));
        assert_eq!(
            gcc.accepts("gcc (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0\r\nCopyright (C) 2023"),
            Ok(())
        );
        assert_eq!(
            gcc.accepts("Apple clang version 21.0.0\r\nTarget: arm64-apple-darwin"),
            Err(
                r#"stdout does not match pattern "(?m)^gcc .* (?<version>\\d+\\.\\d+\\.\\d+)$""#
                    .into()
            )
        );
        // The group overrides the first dotted number in the output.
        let node = check(&json!({"pattern": r"node (?<version>\S+)", "version": "<23"}));
        assert_eq!(node.accepts("npm 30.1.0\nnode 22.4.1"), Ok(()));
        let optional = check(&json!({"pattern": r"tool( (?<version>\S+))?", "version": ">=1"}));
        assert!(
            optional
                .accepts("tool")
                .unwrap_err()
                .contains("did not participate")
        );
        assert!(
            optional
                .accepts("tool v1.2")
                .unwrap_err()
                .contains("\"v1.2\"")
        );
    }
}
