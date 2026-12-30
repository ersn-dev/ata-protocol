//! What in the given inputs ATA does not change (explicitly `fixed` positions, subcommands,
//! filenames matching per-input `files`).

use std::collections::HashSet;

use super::{
    group::is_hidden,
    input::{ProgramInput, value_start},
};

/// How much of an input is shown.
const WIDTH: usize = 60;

/// An input without what ATA may change in it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Kept<'a> {
    /// Each argument up to its value, and the value, or `None` when it may vary.
    arguments: Vec<(&'a str, Option<&'a str>)>,
    /// `None` when `stdin` may vary.
    stdin: Option<&'a [u8]>,
    /// Each file path and its bytes when fixed, or `None` when it may vary.
    files: Vec<(&'a str, Option<&'a [u8]>)>,
    /// Each env variable name and its value when fixed, or `None` when it may vary.
    env: Vec<(&'a str, Option<&'a str>)>,
}

impl<'a> Kept<'a> {
    fn new(input: &'a ProgramInput) -> Self {
        let arguments = input.args.iter().enumerate();
        Self {
            arguments: arguments
                .map(|(index, argument)| {
                    let (name, value) = argument.split_at(start(argument));
                    (name, (!input.arg_varies(index)).then_some(value))
                })
                .collect(),
            stdin: (!input.stdin_varies()).then_some(&input.stdin),
            files: input
                .files
                .iter()
                .map(|(path, bytes)| {
                    (
                        path.as_str(),
                        (!input.file_varies(path)).then_some(bytes.as_slice()),
                    )
                })
                .collect(),
            env: input
                .env
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str(),
                        (!input.env_varies(name)).then_some(value.as_str()),
                    )
                })
                .collect(),
        }
    }

    /// Whether every change that is allowed to `other` is allowed here, from the same input.
    fn covers(&self, other: &Self) -> bool {
        let arguments = self.arguments.iter().zip(&other.arguments);
        let files = self.files.iter().zip(&other.files);
        let env = self.env.iter().zip(&other.env);
        self.arguments.len() == other.arguments.len()
            && self.files.len() == other.files.len()
            && self.env.len() == other.env.len()
            && (self.stdin.is_none() || self.stdin == other.stdin)
            && arguments
                .into_iter()
                .all(|(this, other)| this.0 == other.0 && (this.1.is_none() || this.1 == other.1))
            && files
                .into_iter()
                .all(|(this, other)| this.0 == other.0 && (this.1.is_none() || this.1 == other.1))
            && env
                .into_iter()
                .all(|(this, other)| this.0 == other.0 && (this.1.is_none() || this.1 == other.1))
    }
}

/// Where the value of an argument starts; the end of an option without one.
fn start(argument: &str) -> usize {
    value_start(argument).unwrap_or(argument.len())
}

fn holds_something(input: &ProgramInput) -> bool {
    let stdin = !input.stdin.is_empty() && !input.stdin_varies();
    let args = input
        .args
        .iter()
        .enumerate()
        .any(|(index, argument)| !input.arg_varies(index) && value_start(argument).is_some());
    let files = input.files.keys().any(|path| !input.file_varies(path));
    let env = input.env.keys().any(|name| !input.env_varies(name));
    stdin || args || files || env
}

/// Indexes of the inputs with a value, stdin, file, or env var that ATA does not vary. Left out
/// are repeated ones and those from which another input allows more.
pub(super) fn never_changed(inputs: &[ProgramInput]) -> Vec<usize> {
    let varying = inputs.iter().filter(|input| input.has_variable_spot());
    let varying: HashSet<_> = varying.map(Kept::new).collect();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for (index, input) in inputs.iter().enumerate() {
        if !holds_something(input) {
            continue;
        }
        let kept = Kept::new(input);
        let covered = varying
            .iter()
            .any(|other| *other != kept && other.covers(&kept));
        if !covered && seen.insert(kept) {
            found.push(index);
        }
    }
    found
}

/// An input on one line, with `…` for what ATA may change.
pub(crate) fn describe(input: &ProgramInput) -> String {
    describe_with(input, true)
}

/// An input on one line as given, without `…`.
pub(crate) fn describe_literal(input: &ProgramInput) -> String {
    describe_with(input, false)
}

fn describe_with(input: &ProgramInput, with_ellipsis: bool) -> String {
    let arguments = input.args.iter().enumerate();
    let mut words: Vec<_> = arguments
        .map(|(index, argument)| {
            if with_ellipsis && input.arg_varies(index) {
                format!("{}…", &argument[..start(argument)])
            } else if argument.is_empty() {
                "\"\"".to_owned()
            } else {
                argument.clone()
            }
        })
        .collect();
    if !input.stdin.is_empty() && (!with_ellipsis || !input.stdin_varies()) {
        words.push(match words.is_empty() {
            true => "stdin".to_owned(),
            false => "(and its stdin)".to_owned(),
        });
    }
    let fixed_files: Vec<_> = input
        .files
        .keys()
        .filter(|path| !with_ellipsis || !input.file_varies(path))
        .map(String::as_str)
        .collect();
    if !fixed_files.is_empty() {
        let joined = fixed_files.join(", ");
        words.push(match words.is_empty() {
            true => format!("file {joined}"),
            false => format!("(and file {joined})"),
        });
    }
    let fixed_env: Vec<_> = input
        .env
        .keys()
        .filter(|name| !with_ellipsis || !input.env_varies(name))
        .map(String::as_str)
        .collect();
    if !fixed_env.is_empty() {
        let joined = fixed_env.join(", ");
        words.push(match words.is_empty() {
            true => format!("env {joined}"),
            false => format!("(and env {joined})"),
        });
    }
    let line = words.join(" ");
    let mut shown = String::new();
    for character in line.chars().take(WIDTH) {
        match is_hidden(character) {
            true => shown.extend(character.escape_default()),
            false => shown.push(character),
        }
    }
    if line.chars().count() > WIDTH {
        shown.push_str(" (shortened)");
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::read_inputs;

    fn found(lines: &[&str]) -> Vec<String> {
        let inputs = read_inputs(&lines.join("\n")).unwrap();
        let found = never_changed(&inputs).into_iter();
        found.map(|index| describe(&inputs[index])).collect()
    }

    #[test]
    fn fixed_and_auto_fixed_positions_are_reported() {
        assert_eq!(
            found(&[
                r#"{"args":["dbl","7"]}"#,
                r#"{"args":["half",{"fixed":"7"}]}"#,
                r#"{"args":["--size=10",{"fixed":"x"}],"stdin":{"fixed":"a"}}"#,
                r#"{"args":[],"stdin":{"fixed":"a"}}"#,
                r#"{"args":[],"files":{"a.txt":{"fixed":"hi"}}}"#,
                r#"{"args":[],"env":{"MODE":{"fixed":"strict"}}}"#,
            ]),
            [
                "dbl …",
                "half 7",
                "--size=… x (and its stdin)",
                "stdin",
                "file a.txt",
                "env MODE",
            ]
        );
    }

    #[test]
    fn auto_varied_inputs_have_nothing_never_changed() {
        assert!(found(&[r#"{"args":["-v","2"],"stdin":"a"}"#]).is_empty());
        assert!(found(&[r#"{"args":["-v"]}"#]).is_empty());
        assert!(found(&[r#"{"args":["7"]}"#]).is_empty());
        assert!(found(&[r#"{"args":[],"files":{"a.txt":"hi"},"env":{"K":"1"}}"#]).is_empty());
        // Covered by another input that allows varying the same position.
        assert_eq!(
            found(&[
                r#"{"args":["round",{"fixed":"7"}]}"#,
                r#"{"args":["round","2"]}"#,
            ]),
            ["round …"]
        );
    }
}
