//! Makes new inputs from the given ones. Each is a given input, or one made before, with one
//! change, so most of it stays valid. The same inputs always give the same new ones.
//!
//! Uses [`ata_host::multiply`] so `ata diff` and `ata --final` share one exact set of auto-vary
//! rules and cross-language edge-case mutators: CLI flags, subcommands, filenames matching
//! per-input `files`, and explicit `fixed` marks stay fixed while other args, stdin, files, and
//! env values vary automatically.

use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    mem,
    ops::Range,
};

use ata_host::multiply::{
    DATES, LARGE_INPUT, LINE_CHANGES, NUMBER_CHANGES, Rng, WORD_CHANGES, change_bytes,
    change_lines, change_numbers, change_text, change_token, dates, ends_with_digit, tokens,
    value_start,
};

use super::input::ProgramInput;

/// How often a change may give a known input before the given inputs count as used up.
const TRIES: usize = 200;
/// How many numbers and words of each given input get every kind of change: the first ones and
/// the last.
const NUMBERS: usize = 3;
const WORDS: usize = 3;

/// What is needed to make the next input.
pub(super) struct Maker<'a> {
    given: &'a [ProgramInput],
    /// Inputs made before, for a second change on top.
    made: Vec<ProgramInput>,
    /// Hashes of all inputs, given and made.
    seen: HashSet<u64>,
    /// Parts of the given inputs that get every kind of change in turn, and how many turns
    /// there were. Between them, changes are picked at random.
    parts: Vec<(usize, Part)>,
    turn: usize,
    rng: Rng,
}

impl<'a> Maker<'a> {
    pub(super) fn new(given: &'a [ProgramInput]) -> Self {
        Self {
            given,
            made: Vec::new(),
            seen: given.iter().map(hash).collect(),
            parts: all_parts(given),
            turn: 0,
            rng: Rng::new(0),
        }
    }

    /// How many given inputs are too large to be changed, although something in them can vary.
    pub(super) fn too_large(&self) -> usize {
        self.given
            .iter()
            .filter(|input| is_large(input) && input.has_variable_spot())
            .count()
    }

    /// `made` when it is new and not too large.
    fn accept(&mut self, mut made: ProgramInput) -> Option<ProgramInput> {
        made.sample = None;
        if is_large(&made) || !self.seen.insert(hash(&made)) {
            return None;
        }
        self.made.push(made.clone());
        Some(made)
    }

    /// The next change of a part of a given input, or `None` when all were made. Neighbours get
    /// different kinds, so a small number of inputs still tries most kinds.
    fn next_part(&mut self) -> Option<ProgramInput> {
        let most = self.parts.iter().map(|(_, part)| part.kinds()).max()?;
        while self.turn < self.parts.len() * most {
            let at = self.turn % self.parts.len();
            let round = self.turn / self.parts.len();
            self.turn += 1;
            let (index, part) = &self.parts[at];
            let kinds = part.kinds();
            if round >= kinds {
                continue;
            }
            let base = &self.given[*index];
            let kind = (round + at) % kinds;
            let made = part.change(base, kind);
            if let Some(made) = made.and_then(|made| self.accept(made)) {
                return Some(made);
            }
        }
        None
    }
}

/// A hash of what a program is given.
fn hash(input: &ProgramInput) -> u64 {
    let mut hasher = DefaultHasher::new();
    (&input.args, &input.stdin, &input.files, &input.env).hash(&mut hasher);
    hasher.finish()
}

fn is_large(input: &ProgramInput) -> bool {
    input.stdin.len() > LARGE_INPUT || input.files.values().any(|bytes| bytes.len() > LARGE_INPUT)
}

/// The parts of all given inputs.
fn all_parts(given: &[ProgramInput]) -> Vec<(usize, Part)> {
    let inputs = given.iter().enumerate();
    inputs
        .filter(|(_, input)| !is_large(input))
        .flat_map(|(index, input)| {
            let parts = parts(input).into_iter();
            parts.map(move |part| (index, part))
        })
        .collect()
}

#[derive(Clone)]
enum Target {
    /// An argument whose value starts at this byte.
    Arg(usize, usize),
    /// Standard input.
    Stdin,
    /// A per-input file by path.
    File(String),
    /// An environment variable by name.
    Env(String),
}

enum LineTarget {
    Stdin,
    File(String),
}

/// A part of a given input that gets every kind of change.
enum Part {
    /// A number or a word in a variable target.
    Token {
        target: Target,
        at: Range<usize>,
        is_number: bool,
    },
    /// All numbers at once: some mistakes need more than one to be large or negative.
    Numbers,
    /// A date such as `2024-01-31` in a variable target.
    Date { target: Target, at: Range<usize> },
    /// The lines of stdin or a per-input UTF-8 file.
    Lines(LineTarget),
}

impl Part {
    fn kinds(&self) -> usize {
        match self {
            Self::Token {
                is_number: true, ..
            } => NUMBER_CHANGES,
            Self::Token { .. } => WORD_CHANGES,
            Self::Numbers => 3,
            Self::Date { .. } => DATES.len(),
            Self::Lines(_) => LINE_CHANGES,
        }
    }

    fn change(&self, base: &ProgramInput, kind: usize) -> Option<ProgramInput> {
        match self {
            Self::Token { target, at, .. } => edit(base, target, |text| {
                change_token(text, at.clone(), kind);
            }),
            Self::Date { target, at } => edit(base, target, |text| {
                text.replace_range(at.clone(), DATES[kind]);
            }),
            Self::Numbers => {
                let mut made = base.clone();
                for (index, start) in variable_args(base) {
                    let text = change_numbers(&base.args[index][start..], kind);
                    made.args[index].replace_range(start.., &text);
                    if value_start(&made.args[index]) != Some(start) {
                        return None;
                    }
                }
                if base.stdin_varies()
                    && let Ok(text) = std::str::from_utf8(&base.stdin)
                {
                    made.stdin = change_numbers(text, kind).into();
                }
                for (path, bytes) in &base.files {
                    if base.file_varies(path)
                        && let Ok(text) = std::str::from_utf8(bytes)
                    {
                        made.files
                            .insert(path.clone(), change_numbers(text, kind).into());
                    }
                }
                for (name, val) in &base.env {
                    if base.env_varies(name) {
                        let next = change_numbers(val, kind);
                        if !next.contains('\0') {
                            made.env.insert(name.clone(), next);
                        }
                    }
                }
                Some(made)
            }
            Self::Lines(LineTarget::Stdin) => {
                let mut made = base.clone();
                let text = std::str::from_utf8(&base.stdin).ok()?;
                let middle = text.split_inclusive('\n').count() / 2;
                made.stdin = change_lines(text, kind, middle);
                Some(made)
            }
            Self::Lines(LineTarget::File(path)) => {
                let mut made = base.clone();
                let bytes = base.files.get(path)?;
                let text = std::str::from_utf8(bytes).ok()?;
                let middle = text.split_inclusive('\n').count() / 2;
                made.files
                    .insert(path.clone(), change_lines(text, kind, middle));
                Some(made)
            }
        }
    }
}

/// `base` with a change in `target`. `None` when an argument became an option or env got NUL.
fn edit(
    base: &ProgramInput,
    target: &Target,
    change: impl FnOnce(&mut String),
) -> Option<ProgramInput> {
    let mut made = base.clone();
    match target {
        Target::Arg(index, start) => {
            change(&mut made.args[*index]);
            (value_start(&made.args[*index]) == Some(*start)).then_some(made)
        }
        Target::Stdin => {
            let mut text = String::from_utf8(mem::take(&mut made.stdin)).ok()?;
            change(&mut text);
            made.stdin = text.into();
            Some(made)
        }
        Target::File(path) => {
            let bytes = made.files.remove(path)?;
            let mut text = String::from_utf8(bytes).ok()?;
            change(&mut text);
            made.files.insert(path.clone(), text.into());
            Some(made)
        }
        Target::Env(name) => {
            let val = made.env.get_mut(name)?;
            change(val);
            (!val.contains('\0')).then_some(made)
        }
    }
}

/// What gets every kind of change in an input.
fn parts(input: &ProgramInput) -> Vec<Part> {
    let stdin = match input.stdin_varies() {
        true => std::str::from_utf8(&input.stdin).unwrap_or_default(),
        false => "",
    };
    let arguments = variable_args(input);
    let mut texts: Vec<(Target, &str, usize)> = Vec::new();
    for &(index, start) in &arguments {
        texts.push((
            Target::Arg(index, start),
            &input.args[index][start..],
            start,
        ));
    }
    if !stdin.is_empty() {
        texts.push((Target::Stdin, stdin, 0));
    }
    for (path, bytes) in &input.files {
        if input.file_varies(path)
            && let Ok(text) = std::str::from_utf8(bytes)
            && !text.is_empty()
        {
            texts.push((Target::File(path.clone()), text, 0));
        }
    }
    for (name, val) in &input.env {
        if input.env_varies(name) && !val.is_empty() {
            texts.push((Target::Env(name.clone()), val.as_str(), 0));
        }
    }
    let (mut numbers, mut words, mut parts) = (Vec::new(), Vec::new(), Vec::new());
    for (target, text, start) in texts {
        let moved = |token: Range<usize>| start + token.start..start + token.end;
        for token in tokens(text) {
            let is_number = ends_with_digit(&text[token.clone()]);
            let found = if is_number { &mut numbers } else { &mut words };
            found.push((target.clone(), moved(token), is_number));
        }
        if parts.len() < NUMBERS {
            parts.extend(dates(text).into_iter().take(NUMBERS).map(|at| Part::Date {
                target: target.clone(),
                at: moved(at),
            }));
        }
    }
    if numbers.len() > 1 {
        parts.push(Part::Numbers);
    }
    for (mut found, limit) in [(numbers, NUMBERS), (words, WORDS)] {
        // The first ones and the last: `[1, 2, 3, 4]` with a limit of 3 gives 1, 2 and 4.
        if found.len() > limit {
            found.drain(limit - 1..found.len() - 1);
        }
        parts.extend(
            found
                .into_iter()
                .map(|(target, at, is_number)| Part::Token {
                    target,
                    at,
                    is_number,
                }),
        );
    }
    if !stdin.is_empty() {
        parts.push(Part::Lines(LineTarget::Stdin));
    }
    for (path, bytes) in &input.files {
        if input.file_varies(path) && std::str::from_utf8(bytes).is_ok_and(|text| !text.is_empty())
        {
            parts.push(Part::Lines(LineTarget::File(path.clone())));
        }
    }
    parts
}

/// The variable arguments and where the value in each starts.
fn variable_args(input: &ProgramInput) -> Vec<(usize, usize)> {
    (0..input.args.len())
        .filter(|&index| input.arg_varies(index))
        .filter_map(|index| Some((index, value_start(&input.args[index])?)))
        .collect()
}

impl Iterator for Maker<'_> {
    type Item = ProgramInput;

    /// An input that was neither given nor made before, or `None` when none was found.
    fn next(&mut self) -> Option<ProgramInput> {
        if self.rng.usize(4) > 0
            && let Some(made) = self.next_part()
        {
            return Some(made);
        }
        for _ in 0..TRIES {
            // Mostly the given inputs; sometimes a second change on top of an earlier one.
            let base = if self.rng.usize(4) == 0 && !self.made.is_empty() {
                &self.made[self.rng.usize(self.made.len())]
            } else {
                &self.given[self.rng.usize(self.given.len())]
            };
            if is_large(base) {
                continue;
            }
            let made = multiply(base, &mut self.rng);
            if let Some(made) = made.and_then(|made| self.accept(made)) {
                return Some(made);
            }
        }
        self.next_part()
    }
}

/// A place in an input that can change.
enum Spot {
    /// The value of this argument, which starts at this byte.
    Argument(usize, usize),
    Stdin,
    File(String),
    Env(String),
}

/// `input` with one change, or `None` when nothing in it can change.
fn multiply(input: &ProgramInput, rng: &mut Rng) -> Option<ProgramInput> {
    let mut spots: Vec<_> = variable_args(input)
        .into_iter()
        .map(|(index, start)| Spot::Argument(index, start))
        .collect();
    let arg_count = spots.len();
    if input.stdin_varies() {
        // As likely as all arguments together: it often holds most of the input.
        spots.extend((0..arg_count.max(1)).map(|_| Spot::Stdin));
    }
    for path in input.files.keys() {
        if input.file_varies(path) {
            spots.push(Spot::File(path.clone()));
        }
    }
    for name in input.env.keys() {
        if input.env_varies(name) {
            spots.push(Spot::Env(name.clone()));
        }
    }
    if spots.is_empty() {
        return None;
    }
    let mut made = input.clone();
    match spots.swap_remove(rng.usize(spots.len())) {
        Spot::Argument(index, start) => {
            let text = change_text(&made.args[index][start..], rng);
            made.args[index].replace_range(start.., &text);
            // The change must not turn a value into an option.
            if value_start(&made.args[index]) != Some(start) {
                return None;
            }
        }
        Spot::Stdin => {
            made.stdin = mutate_bytes(made.stdin, rng);
        }
        Spot::File(path) => {
            let bytes = made.files.remove(&path)?;
            made.files.insert(path, mutate_bytes(bytes, rng));
        }
        Spot::Env(name) => {
            let current = made.env.get(&name)?;
            let next = change_text(current, rng);
            if next.contains('\0') {
                return None;
            }
            made.env.insert(name, next);
        }
    }
    Some(made)
}

fn mutate_bytes(bytes: Vec<u8>, rng: &mut Rng) -> Vec<u8> {
    if bytes.is_empty() {
        return b"a\n".to_vec();
    }
    match String::from_utf8(bytes) {
        Ok(text) if rng.usize(4) == 0 => {
            let count = text.split_inclusive('\n').count().max(1);
            change_lines(&text, rng.usize(LINE_CHANGES), rng.usize(count))
        }
        Ok(text) => change_text(&text, rng).into_bytes(),
        Err(bytes) => change_bytes(bytes.into_bytes(), rng),
    }
}

#[cfg(test)]
mod tests {
    use ata_host::multiply::change_number;

    use super::*;

    fn input(args: &[&str], stdin: &str) -> ProgramInput {
        ProgramInput {
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            stdin: stdin.into(),
            ..ProgramInput::default()
        }
    }

    fn made(given: &[ProgramInput], count: usize) -> Vec<ProgramInput> {
        Maker::new(given).take(count).collect()
    }

    #[test]
    fn made_inputs_are_new_and_the_same_every_time() {
        let given = [input(&["2.5", "ab"], ""), input(&[], "1 2\n3\n")];
        let first = made(&given, 100);
        assert_eq!(first.len(), 100);
        assert_eq!(first, made(&given, 100));
        let unique: HashSet<_> = first.iter().chain(&given).map(hash).collect();
        assert_eq!(unique.len(), 102);
    }

    #[test]
    fn what_languages_treat_differently_is_always_tried() {
        let numbers = made(&[input(&["7"], "")], 60);
        for number in [
            "0",
            "-7",
            "7.5",
            "2147483648",
            "9007199254740993",
            "9223372036854775808",
            "8",
            "6",
            "7.0",
            "",
            "7abc",
            "70",
            "1",
            "-0",
            "07",
            "7e3",
            "+7",
            " 7",
            "1_000",
            "0x10",
            "NaN",
            "1e400",
            "7,5",
            ".5",
            "0.1",
            "0.125",
            "1.005",
            "٣",
        ] {
            assert!(numbers.contains(&input(&[number], "")), "{number:?}");
        }
        let words = made(&[input(&["len", "Abc"], "")], 60);
        for word in [
            "",
            "Abc😀",
            "Abcé",
            "ABC",
            "abc",
            "Abce\u{301}",
            "Abcİß",
            "Abc\u{a0}Abc",
            "AbcAbc",
            "A",
            "0",
            "null",
            "é",
            "True",
        ] {
            assert!(words.contains(&input(&["len", word], "")), "{word:?}");
        }
        let lines = made(&[input(&[], "a b\nc d\n")], 80);
        for stdin in [
            &b"a b\r\nc d\r\n"[..],
            b"a b\nc d",
            b"a b\n\nc d\n",
            b"",
            b"a b\n",
            b"a b\nc d\nc d\n",
            b"c d\na b\n",
            b"\xef\xbb\xbfa b\nc d\n",
            b"a b\n  c d\t\n",
            b"a b\n\0c d\n",
            b"a b\nc d\xe2\x80\xa8x\x0cx\rx\n",
            b"a\tb\nc\td\n",
            b"a b\nc d\n\xff",
        ] {
            assert!(
                lines.iter().any(|made| made.stdin == stdin),
                "{:?}",
                String::from_utf8_lossy(stdin)
            );
        }
    }

    #[test]
    fn mistakes_that_need_more_than_one_change_are_tried() {
        let holds = |given: &[ProgramInput], expected: &ProgramInput| {
            let found = made(given, 120);
            assert!(found.contains(expected), "{expected:?}");
        };
        // All numbers at once.
        holds(
            &[input(&[], "3\n4\n")],
            &input(&[], "9999999999\n9999999999\n"),
        );
        holds(
            &[input(&["sum", "3", "4"], "")],
            &input(&["sum", "-3", "-4"], ""),
        );
        // A separator that comes twice, and a number that sorts differently as text.
        holds(&[input(&[], "a=b\n")], &input(&[], "a=a=b\n"));
        holds(&[input(&[], "port=80\n")], &input(&[], "port=80=80\n"));
        holds(&[input(&[], "120 95\n")], &input(&[], "12 95\n"));
        // Dates, null in JSON, more lines and a very long one.
        holds(&[input(&["2023-03-01"], "")], &input(&["1900-03-01"], ""));
        holds(
            &[input(&[], "[{\"a\":\"x\"}]")],
            &input(&[], "[{\"a\":null}]"),
        );
        holds(
            &[input(&[], "b,1\na,1\n")],
            &input(&[], &"b,1\na,1\n".repeat(8)),
        );
        let long = made(&[input(&[], "one\n")], 60);
        assert!(long.iter().any(|made| made.stdin.len() > 64 * 1024));
    }

    #[test]
    fn auto_vary_preserves_flags_subcommands_filenames_and_fixed_marks() {
        let mut given = input(&["eval", "--dry-run", "rules.txt", "-7"], "a 1\n");
        given
            .files
            .insert("rules.txt".into(), b"allow 10\n".to_vec());
        given.env.insert("MODE".into(), "fast".into());
        given.fixed.push(3);
        given.fixed_stdin = true;
        given.fixed_env.insert("MODE".into());

        let found = made(&[given.clone()], 60);
        assert!(found.len() >= 30);
        for candidate in &found {
            assert_eq!(candidate.args, given.args);
            assert_eq!(candidate.stdin, given.stdin);
            assert_eq!(candidate.env, given.env);
            assert_ne!(candidate.files["rules.txt"], given.files["rules.txt"]);
        }

        // Fixed file leaves nothing to vary -> empty output.
        let mut all_fixed = given;
        all_fixed.fixed_files.insert("rules.txt".into());
        assert_eq!(made(&[all_fixed], 5), []);

        // Option without value or empty input -> nothing to vary.
        assert_eq!(made(&[input(&["-v"], "")], 5), []);
        assert_eq!(made(&[input(&[], "")], 5), []);
    }

    #[test]
    fn explicit_vary_overrides_auto_fixed_subcommand() {
        let mut given = input(&["eval", "7"], "");
        given.vary.push(0);
        given.fixed.push(1);
        let found = made(&[given.clone()], 30);
        assert!(!found.is_empty());
        assert!(
            found
                .iter()
                .all(|m| m.args[0] != "eval" && m.args[1] == "7")
        );
    }

    #[test]
    fn env_auto_varies_when_not_fixed() {
        let mut given = input(&[], "");
        given.env.insert("COUNT".into(), "10".into());
        let found = made(&[given], 30);
        assert!(found.len() >= 20);
        assert!(found.iter().all(|m| m.env["COUNT"] != "10"));
    }

    #[test]
    fn large_inputs_are_not_changed_and_none_is_made() {
        let given = [
            input(&[], &"a 1\n".repeat(100_000)),
            input(&[], &"b 2\n".repeat(20_000)),
        ];
        let mut maker = Maker::new(&given);
        assert_eq!(maker.too_large(), 1);
        let made: Vec<_> = maker.by_ref().take(100).collect();
        assert_eq!(made.len(), 100);
        assert!(made.iter().all(|made| made.stdin.len() <= LARGE_INPUT));
        assert!(
            !made
                .iter()
                .any(|made| made.stdin.starts_with(b"a 1\na 1\na 1\n"))
        );
    }

    #[test]
    fn numbers_keep_their_width_and_sign() {
        assert_eq!(change_number("2.5", 2), "2.5");
        assert_eq!(change_number("2.5", 8), "2");
        assert_eq!(change_number("-3", 1), "3");
        assert_eq!(change_number("09", 6), "10");
        assert_eq!(change_number("01", 6), "02");
        assert_eq!(change_number("0", 7), "-1");
        assert_eq!(change_number(&"9".repeat(50), 6), "9".repeat(100));
    }

    #[test]
    fn many_given_inputs_share_the_kinds() {
        let many: Vec<_> = (100..200).map(|n| input(&[&n.to_string()], "")).collect();
        let made: Vec<_> = made(&many, 80)
            .iter()
            .map(|made| made.args.concat())
            .collect();
        for expected in ["2147483648", "9007199254740993", ""] {
            assert!(made.iter().any(|made| made == expected), "{expected:?}");
        }
        assert!(made.iter().any(|made| made.starts_with('-')));
    }

    #[test]
    fn numbers_and_words_are_found_in_text() {
        let found = |text: &'static str| -> Vec<&str> {
            tokens(text).into_iter().map(|token| &text[token]).collect()
        };
        assert_eq!(found("2024-01-31"), ["2024", "01", "31"]);
        assert_eq!(found("{\"a\":-1.5,\"é\":[2]}"), ["a", "-1.5", "é", "2"]);
        assert_eq!(found("1.2.3 5."), ["1.2", "3", "5"]);
        assert_eq!(found("--"), Vec::<&str>::new());
    }

    #[test]
    fn empty_stdin_with_explicit_vary_produces_mutations() {
        let given = ProgramInput {
            vary_stdin: true,
            ..ProgramInput::default()
        };
        let found = made(&[given], 10);
        assert!(found.len() >= 5, "{found:?}");
        assert!(found.iter().any(|m| !m.stdin.is_empty()));
    }

    #[test]
    fn bytes_that_are_not_text_change_too() {
        let given = ProgramInput {
            stdin: vec![0xff, 0xfe, 0x00],
            ..ProgramInput::default()
        };
        assert_eq!(made(&[given], 10).len(), 10);
    }
}
