//! Makes an input smaller while it still shows the same difference: leaves out lines and
//! characters of what is marked with `vary`. Everything else stays, because without
//! `--dry-run`, for example, a program may do what nobody asked for.

use std::collections::HashSet;

use super::input::{ProgramInput, value_start};

/// The smallest input found from `input` on. `holds` runs a candidate and says whether it still
/// shows the difference, or `None` to stop. At most `tries` candidates are run.
pub(super) fn shrink(
    mut input: ProgramInput,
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
    loop {
        let size = input.size();
        if pass(&mut input, &mut holds).is_none() || input.size() == size {
            return input;
        }
    }
}

/// Try every part once. `None` when `holds` asked to stop; `input` keeps what was reached.
fn pass(
    input: &mut ProgramInput,
    holds: &mut impl FnMut(&ProgramInput) -> Option<bool>,
) -> Option<()> {
    let lines = |stdin: &[u8]| -> Vec<Vec<u8>> {
        stdin
            .split_inclusive(|&byte| byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect()
    };
    if input.vary_stdin {
        reduce(
            input,
            holds,
            |input| lines(&input.stdin),
            |input, lines| {
                input.stdin = lines.concat();
            },
        )?;
    }
    for index in input.vary.clone() {
        let Some(start) = value_start(&input.args[index]) else {
            continue;
        };
        // What is left of a value must not be an option.
        let mut holds = |input: &ProgramInput| {
            if value_start(&input.args[index]) == Some(start) {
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
    if !input.vary_stdin {
        Some(())
    } else if std::str::from_utf8(&input.stdin).is_ok() {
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
            vary: Vec::new(),
            vary_stdin: true,
        }
    }

    #[test]
    fn only_what_shows_the_difference_is_left() {
        let mut start = input(&["12.5", "7"], "one\ntwo x three\nfour\n");
        start.vary = vec![0, 1];
        let small = shrink(start, 500, |input| {
            let text = String::from_utf8_lossy(&input.stdin);
            Some(text.contains('x') && input.args.iter().any(|arg| arg.contains(".5")))
        });
        assert_eq!(small.args, [".5", ""]);
        assert_eq!(small.stdin, b"x");
        assert!(small.sample.is_none());
    }

    #[test]
    fn only_marked_values_get_smaller() {
        for args in [
            &["--out", "result", "data.txt"][..],
            &["--dry-run", "1"],
            &["--delete", "0"],
            &["undelete"],
            &["--delete=false", "7"],
        ] {
            let start = input(args, "text\n");
            let small = shrink(start.clone(), 500, |_| Some(true));
            assert!(small.stdin.is_empty());
            assert_eq!((small.args, small.env), (start.args, start.env));
        }
        let mut start = input(
            &["undelete", "--size=10", "a-b", "7"],
            "{\"dry_run\": true}",
        );
        start.vary = vec![1, 2];
        start.vary_stdin = false;
        let small = shrink(start.clone(), 500, |_| Some(true));
        assert_eq!(small.args, ["undelete", "--size=", "", "7"]);
        assert_eq!(small.stdin, start.stdin);
        // What is left never becomes an option.
        let small = shrink(start, 500, |input| {
            assert_ne!(input.args[2], "-b");
            Some(input.args[2].ends_with('b'))
        });
        assert_eq!(small.args[2], "b");
    }

    #[test]
    fn the_search_ends() {
        let mut left = 3;
        let small = shrink(input(&["1", "2"], "a\nb\n"), 500, |_| {
            left -= 1;
            (left > 0).then_some(true)
        });
        assert!(small.stdin.is_empty());
        let start = input(&["1"], "");
        let unchanged = shrink(start.clone(), 500, |_| None);
        assert_eq!(unchanged, start);

        // Many texts, but all of them the same: one more or less of the same character.
        let mut runs = 0;
        let long = input(&[], &"x".repeat(100_000));
        let small = shrink(long, 60, |input| {
            runs += 1;
            Some(input.stdin.len() > 65_536)
        });
        assert!(runs <= 60 && small.stdin.len() < 100_000);
    }
}
