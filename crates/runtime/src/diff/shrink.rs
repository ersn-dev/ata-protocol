//! Makes an input smaller while it still shows the same difference: leaves out lines and
//! characters of variable spots (args, stdin, per-input files, env). Flags, subcommands,
//! filenames matching `files`, and explicitly `fixed` spots stay untouched.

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

/// Try every variable part once. `None` when `holds` asked to stop; `input` keeps what was
/// reached.
fn pass(
    input: &mut ProgramInput,
    holds: &mut impl FnMut(&ProgramInput) -> Option<bool>,
) -> Option<()> {
    let lines = |bytes: &[u8]| -> Vec<Vec<u8>> {
        bytes
            .split_inclusive(|&byte| byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect()
    };
    if input.stdin_varies() {
        reduce(
            input,
            holds,
            |input| lines(&input.stdin),
            |input, lines| {
                input.stdin = lines.concat();
            },
        )?;
    }
    let variable_args: Vec<usize> = (0..input.args.len())
        .filter(|&index| input.arg_varies(index))
        .collect();
    for index in variable_args {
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
    let variable_files: Vec<String> = input
        .files
        .keys()
        .filter(|path| input.file_varies(path))
        .cloned()
        .collect();
    for path in variable_files {
        reduce(
            input,
            holds,
            |input| lines(input.files.get(&path).map_or(&[], Vec::as_slice)),
            |input, parts| {
                if let Some(entry) = input.files.get_mut(&path) {
                    *entry = parts.concat();
                }
            },
        )?;
        if input
            .files
            .get(&path)
            .is_some_and(|bytes| std::str::from_utf8(bytes).is_ok())
        {
            reduce(
                input,
                holds,
                |input| {
                    String::from_utf8_lossy(input.files.get(&path).map_or(&[], Vec::as_slice))
                        .chars()
                        .collect()
                },
                |input, text: Vec<char>| {
                    if let Some(entry) = input.files.get_mut(&path) {
                        *entry = text.into_iter().collect::<String>().into_bytes();
                    }
                },
            )?;
        } else {
            reduce(
                input,
                holds,
                |input| input.files.get(&path).cloned().unwrap_or_default(),
                |input, bytes| {
                    if let Some(entry) = input.files.get_mut(&path) {
                        *entry = bytes;
                    }
                },
            )?;
        }
    }
    let variable_env: Vec<String> = input
        .env
        .keys()
        .filter(|name| input.env_varies(name))
        .cloned()
        .collect();
    for name in variable_env {
        reduce(
            input,
            holds,
            |input| {
                input
                    .env
                    .get(&name)
                    .map_or_else(Vec::new, |val| val.chars().collect())
            },
            |input, text: Vec<char>| {
                if let Some(entry) = input.env.get_mut(&name) {
                    *entry = text.into_iter().collect();
                }
            },
        )?;
    }
    if !input.stdin_varies() {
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
            ..ProgramInput::default()
        }
    }

    #[test]
    fn only_what_shows_the_difference_is_left() {
        let start = input(&["12.5", "7"], "one\ntwo x three\nfour\n");
        let small = shrink(start, 500, |input| {
            let text = String::from_utf8_lossy(&input.stdin);
            Some(text.contains('x') && input.args.iter().any(|arg| arg.contains(".5")))
        });
        assert_eq!(small.args, [".5", ""]);
        assert_eq!(small.stdin, b"x");
        assert!(small.sample.is_none());
    }

    #[test]
    fn fixed_subcommands_flags_and_filenames_stay_while_variable_spots_shrink() {
        let mut start = input(
            &["undelete", "--size=10", "a-b", "data.txt", "7"],
            "{\"dry_run\": true}",
        );
        start
            .files
            .insert("data.txt".into(), b"line1\nkeep\nline3\n".to_vec());
        start.fixed = vec![4];
        start.fixed_stdin = true;
        start.fixed_env.insert("A".into());
        let small = shrink(start.clone(), 500, |candidate| {
            Some(
                candidate
                    .files
                    .get("data.txt")
                    .is_some_and(|b| b.windows(4).any(|w| w == b"keep")),
            )
        });
        assert_eq!(small.args, ["undelete", "--size=", "", "data.txt", "7"]);
        assert_eq!(small.stdin, start.stdin);
        assert_eq!(small.env, start.env);
        assert_eq!(small.files["data.txt"], b"keep");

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
