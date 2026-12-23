//! Makes an input smaller while it still shows the same difference: leaves out lines of stdin,
//! then characters of stdin and of values. Every argument and variable stays, because without
//! `--dry-run`, for example, a program may do what nobody asked for.

use std::{collections::HashSet, path::Path};

use super::{
    input::ProgramInput,
    multiply::{changeable, has_subcommand},
};

/// The smallest input found from `input` on. `holds` runs a candidate and says whether it still
/// shows the difference, or `None` to stop. At most `tries` candidates are run.
pub(super) fn shrink(
    mut input: ProgramInput,
    directory: &Path,
    tries: usize,
    mut holds: impl FnMut(&ProgramInput) -> Option<bool>,
) -> ProgramInput {
    let mut tried = HashSet::new();
    let mut repeated = 0;
    let mut holds = |candidate: &ProgramInput| {
        if !tried.insert(candidate.clone()) {
            // In a long run of one character, every shorter text comes up again and again.
            repeated += 1;
            return (repeated <= tries).then_some(false);
        }
        if tried.len() > tries {
            return None;
        }
        holds(candidate)
    };
    // Judged once: a word that got shorter is still the same word.
    let subcommand = has_subcommand(&input.args);
    loop {
        let size = input.size();
        if pass(&mut input, directory, subcommand, &mut holds).is_none() || input.size() == size {
            return input;
        }
    }
}

/// Try every part once. `None` when `holds` asked to stop; `input` keeps what was reached.
fn pass(
    input: &mut ProgramInput,
    directory: &Path,
    subcommand: bool,
    holds: &mut impl FnMut(&ProgramInput) -> Option<bool>,
) -> Option<()> {
    let lines = |stdin: &[u8]| -> Vec<Vec<u8>> {
        stdin
            .split_inclusive(|&byte| byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect()
    };
    reduce(
        input,
        holds,
        |input| lines(&input.stdin),
        |input, lines| {
            input.stdin = lines.concat();
        },
    )?;
    for index in usize::from(subcommand)..input.args.len() {
        let Some(start) = changeable(&input.args[index], directory) else {
            continue;
        };
        // What is left of a value must not be an option or a path.
        let mut holds = |input: &ProgramInput| {
            if changeable(&input.args[index], directory) == Some(start) {
                holds(input)
            } else {
                Some(false)
            }
        };
        reduce(
            input,
            &mut holds,
            |input| input.args[index][start..].chars().collect(),
            |input, text: Vec<char>| {
                let text: String = text.into_iter().collect();
                input.args[index].replace_range(start.., &text);
            },
        )?;
    }
    if std::str::from_utf8(&input.stdin).is_ok() {
        reduce(
            input,
            holds,
            |input| String::from_utf8_lossy(&input.stdin).chars().collect(),
            |input, text: Vec<char>| input.stdin = text.into_iter().collect::<String>().into(),
        )
    } else {
        reduce(
            input,
            holds,
            |input| input.stdin.clone(),
            |input, bytes| {
                input.stdin = bytes;
            },
        )
    }
}

/// Leave out as many items of one part as possible: all of them, then halves, down to one.
fn reduce<T: Clone>(
    input: &mut ProgramInput,
    holds: &mut impl FnMut(&ProgramInput) -> Option<bool>,
    get: impl Fn(&ProgramInput) -> Vec<T>,
    set: impl Fn(&mut ProgramInput, Vec<T>),
) -> Option<()> {
    let mut items = get(input);
    let mut chunk = items.len();
    while chunk > 0 {
        let mut start = 0;
        while start < items.len() {
            let mut fewer = items.clone();
            fewer.drain(start..(start + chunk).min(items.len()));
            let mut candidate = input.clone();
            candidate.sample = None;
            set(&mut candidate, fewer.clone());
            if holds(&candidate)? {
                *input = candidate;
                items = fewer;
            } else {
                start += chunk;
            }
        }
        chunk /= 2;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(args: &[&str], stdin: &str) -> ProgramInput {
        ProgramInput {
            sample: Some("a.txt".into()),
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            stdin: stdin.into(),
            env: [("A".to_owned(), "1".to_owned())].into(),
        }
    }

    #[test]
    fn only_what_shows_the_difference_is_left() {
        let start = input(&["12.5", "7"], "one\ntwo x three\nfour\n");
        let small = shrink(start, Path::new("."), 500, |input| {
            let text = String::from_utf8_lossy(&input.stdin);
            Some(text.contains('x') && input.args.iter().any(|arg| arg.contains(".5")))
        });
        assert_eq!(small.args, [".5", ""]);
        assert_eq!(small.stdin, b"x");
        assert!(small.sample.is_none());
    }

    #[test]
    fn every_argument_and_variable_stays() {
        for args in [
            &["--out", "result", "data.txt"][..],
            &["--dry-run"],
            &["/tmp/a/b", "--out=/tmp/c"],
            &["delete", "x"],
            &["--delete=false", "7"],
            &["1", "2", "3"],
        ] {
            let start = input(args, "text\n");
            let small = shrink(start.clone(), Path::new("."), 500, |_| Some(true));
            assert!(small.stdin.is_empty());
            assert_eq!(small.args.len(), args.len(), "{:?}", small.args);
            assert_eq!(small.env, start.env);
            for kept in args.iter().filter(|arg| arg.contains(['-', '.', '/', 'd'])) {
                assert!(small.args.iter().any(|arg| arg == kept), "{:?}", small.args);
            }
        }
    }

    #[test]
    fn the_search_ends() {
        let mut left = 3;
        let small = shrink(
            input(&["1", "2", "3", "4"], "a\nb\n"),
            Path::new("."),
            500,
            |_| {
                left -= 1;
                (left > 0).then_some(true)
            },
        );
        assert!(small.stdin.is_empty());
        let start = input(&["1"], "");
        let unchanged = shrink(start.clone(), Path::new("."), 500, |_| None);
        assert_eq!(unchanged, start);

        // Many texts, but all of them the same: one more or less of the same character.
        let mut runs = 0;
        let long = input(&[], &"x".repeat(100_000));
        let small = shrink(long, Path::new("."), 60, |input| {
            runs += 1;
            Some(input.stdin.len() > 65_536)
        });
        assert!(runs <= 60 && small.stdin.len() < 100_000);
    }
}
