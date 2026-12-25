//! What in the given inputs ATA may not change. Without it, "no difference" would hide that a
//! value was only tried as it was given.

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
    /// Each argument up to its value, and the value, or `None` when it is marked.
    arguments: Vec<(&'a str, Option<&'a str>)>,
    /// `None` when it is marked.
    stdin: Option<&'a [u8]>,
}

impl<'a> Kept<'a> {
    fn new(input: &'a ProgramInput) -> Self {
        let arguments = input.args.iter().enumerate();
        Self {
            arguments: arguments
                .map(|(index, argument)| {
                    let (name, value) = argument.split_at(start(argument));
                    (name, (!input.vary.contains(&index)).then_some(value))
                })
                .collect(),
            stdin: (!input.vary_stdin).then_some(&input.stdin),
        }
    }

    /// Whether every change that is allowed to `other` is allowed here, from the same input.
    fn covers(&self, other: &Self) -> bool {
        let arguments = self.arguments.iter().zip(&other.arguments);
        self.arguments.len() == other.arguments.len()
            && (self.stdin.is_none() || self.stdin == other.stdin)
            && arguments
                .into_iter()
                .all(|(this, other)| this.0 == other.0 && (this.1.is_none() || this.1 == other.1))
    }
}

/// Where the value of an argument starts; the end of an option without one.
fn start(argument: &str) -> usize {
    value_start(argument).unwrap_or(argument.len())
}

fn holds_something(input: &ProgramInput) -> bool {
    let stdin = !input.vary_stdin && !input.stdin.is_empty();
    let mut arguments = input.args.iter().enumerate();
    stdin
        || arguments.any(|(index, argument)| {
            !input.vary.contains(&index) && value_start(argument).is_some()
        })
}

/// Indexes of the inputs with a value or a stdin that is not marked. Left out are repeated ones
/// and those from which another input allows more: `round 7` next to a marked `round 2`.
pub(super) fn never_changed(inputs: &[ProgramInput]) -> Vec<usize> {
    let marked = inputs
        .iter()
        .filter(|input| input.vary_stdin || !input.vary.is_empty());
    let marked: HashSet<_> = marked.map(Kept::new).collect();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for (index, input) in inputs.iter().enumerate() {
        if !holds_something(input) {
            continue;
        }
        let kept = Kept::new(input);
        let covered = marked
            .iter()
            .any(|other| *other != kept && other.covers(&kept));
        if !covered && seen.insert(kept) {
            found.push(index);
        }
    }
    found
}

/// An input on one line, with `…` for what ATA may change.
pub(super) fn describe(input: &ProgramInput) -> String {
    let arguments = input.args.iter().enumerate();
    let mut words: Vec<_> = arguments
        .map(|(index, argument)| match input.vary.contains(&index) {
            true => format!("{}…", &argument[..start(argument)]),
            false if argument.is_empty() => "\"\"".to_owned(),
            false => argument.clone(),
        })
        .collect();
    if !input.vary_stdin && !input.stdin.is_empty() {
        words.push(match words.is_empty() {
            true => "stdin".to_owned(),
            false => "(and its stdin)".to_owned(),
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
    fn a_mark_does_not_hide_what_is_not_marked() {
        assert_eq!(
            found(&[
                r#"{"args":["dbl",{"vary":"7"}]}"#,
                r#"{"args":["half","7"]}"#,
                r#"{"args":["--dry-run","1","purge","4"]}"#,
                r#"{"args":[{"vary":"--size=10"},"x"],"stdin":"a"}"#,
                r#"{"args":[],"stdin":"a"}"#,
            ]),
            [
                "dbl …",
                "half 7",
                "--dry-run 1 purge 4",
                "--size=… x (and its stdin)",
                "stdin"
            ]
        );
    }

    #[test]
    fn what_another_input_changes_is_left_out() {
        assert_eq!(
            found(&[
                r#"{"args":["round","7"]}"#,
                r#"{"args":["round",{"vary":"2"}]}"#,
                r#"{"args":["round",{"vary":"3"}]}"#,
            ]),
            ["round …"]
        );
        // An option with another name, or a stdin the marked input does not have, is not covered.
        assert_eq!(
            found(&[
                r#"{"args":[{"vary":"--size=1"}]}"#,
                r#"{"args":["--count=1"]}"#,
                r#"{"args":["--size=2"],"stdin":"a"}"#,
            ]),
            ["--count=1", "--size=2 (and its stdin)"]
        );
        assert!(found(&[r#"{"args":["-v",{"vary":"2"}],"stdin":{"vary":"a"}}"#]).is_empty());
        assert!(found(&[r#"{"args":["-v"]}"#]).is_empty());
    }
}
