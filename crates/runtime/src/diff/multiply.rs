//! Makes new inputs from the given ones. Each is a given input, or one made before, with one
//! change, so most of it stays valid. The same inputs always give the same new ones.
//!
//! ATA cannot know what an argument means, and a program may delete files. So only stdin and the
//! values marked with `vary` change: never another argument, an option or a variable.

use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    mem,
    ops::Range,
};

use ata_host::fuzzer::Rng;

use super::input::{ProgramInput, value_start};

/// How often a change may give a known input before the given inputs count as used up.
const TRIES: usize = 200;
/// How many numbers and words of each given input get every kind of change: the first ones and
/// the last.
const NUMBERS: usize = 3;
const WORDS: usize = 3;

/// An input with more on stdin than this is not changed, and none larger is made.
const LARGE: usize = 256 << 10;
/// What is needed to make the next input.
pub(super) struct Maker<'a> {
    given: &'a [ProgramInput],
    /// Whether arguments stay as they are.
    keep_arguments: bool,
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
    pub(super) fn new(given: &'a [ProgramInput], keep_arguments: bool) -> Self {
        Self {
            given,
            keep_arguments,
            made: Vec::new(),
            seen: given.iter().map(hash).collect(),
            parts: all_parts(given, keep_arguments),
            turn: 0,
            rng: Rng::new(0),
        }
    }

    /// How many given inputs are too large to be changed.
    pub(super) fn too_large(&self) -> usize {
        self.given.iter().filter(|input| is_large(input)).count()
    }

    /// Change no arguments from now on.
    pub(super) fn keep_arguments(&mut self) {
        self.keep_arguments = true;
        self.made.clear();
        self.parts = all_parts(self.given, true);
        self.turn = 0;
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
    (&input.args, &input.stdin, &input.env).hash(&mut hasher);
    hasher.finish()
}

fn is_large(input: &ProgramInput) -> bool {
    input.stdin.len() > LARGE
}

/// The parts of all given inputs.
fn all_parts(given: &[ProgramInput], keep_arguments: bool) -> Vec<(usize, Part)> {
    let inputs = given.iter().enumerate();
    inputs
        .filter(|(_, input)| !is_large(input))
        .flat_map(|(index, input)| {
            let parts = parts(input, keep_arguments).into_iter();
            parts.map(move |part| (index, part))
        })
        .collect()
}

/// A part of a given input that gets every kind of change.
enum Part {
    /// A number or a word, in stdin or in an argument whose value starts at this byte.
    Token {
        argument: Option<(usize, usize)>,
        at: Range<usize>,
        is_number: bool,
    },
    /// All numbers at once: some mistakes need more than one to be large or negative.
    Numbers,
    /// A date such as `2024-01-31` in stdin or in an argument.
    Date {
        argument: Option<(usize, usize)>,
        at: Range<usize>,
    },
    /// The lines of stdin.
    Lines,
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
            Self::Lines => LINE_CHANGES,
        }
    }

    fn change(&self, base: &ProgramInput, kind: usize) -> Option<ProgramInput> {
        match self {
            Self::Token { argument, at, .. } => edit(base, *argument, |text| {
                change_token(text, at.clone(), kind);
            }),
            Self::Date { argument, at } => edit(base, *argument, |text| {
                text.replace_range(at.clone(), DATES[kind]);
            }),
            Self::Numbers => {
                let mut made = base.clone();
                for (index, start) in marked_values(base) {
                    let text = change_numbers(&base.args[index][start..], kind);
                    made.args[index].replace_range(start.., &text);
                    if value_start(&made.args[index]) != Some(start) {
                        return None;
                    }
                }
                if let Ok(text) = std::str::from_utf8(&base.stdin) {
                    made.stdin = change_numbers(text, kind).into();
                }
                Some(made)
            }
            Self::Lines => {
                let mut made = base.clone();
                let text = std::str::from_utf8(&base.stdin).ok()?;
                let middle = text.split_inclusive('\n').count() / 2;
                made.stdin = change_lines(text, kind, middle);
                Some(made)
            }
        }
    }
}

/// `base` with a change in an argument whose value starts at a byte, or in stdin. `None` when
/// the argument became an option.
fn edit(
    base: &ProgramInput,
    argument: Option<(usize, usize)>,
    change: impl FnOnce(&mut String),
) -> Option<ProgramInput> {
    let mut made = base.clone();
    if let Some((index, start)) = argument {
        change(&mut made.args[index]);
        (value_start(&made.args[index]) == Some(start)).then_some(made)
    } else {
        let mut text = String::from_utf8(mem::take(&mut made.stdin)).ok()?;
        change(&mut text);
        made.stdin = text.into();
        Some(made)
    }
}

/// Days that programs count wrong: no leap year in 1900, a leap day, the first day of Unix
/// time, a day in summer time, the last day of a year, and one that does not exist.
const DATES: [&str; 6] = [
    "1900-03-01",
    "2024-02-29",
    "1970-01-01",
    "2024-07-15",
    "2024-12-31",
    "2023-02-30",
];

/// The dates `YYYY-MM-DD` in `text`.
fn dates(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let is_date = |date: &[u8]| {
        date.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    };
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    (0..bytes.len().saturating_sub(9))
        .filter(|&at| is_date(&bytes[at..at + 10]))
        .filter(|&at| !digit(at + 10) && (at == 0 || !digit(at - 1)))
        .map(|at| at..at + 10)
        .collect()
}

/// Make every number in `text` large, negative or zero.
fn change_numbers(text: &str, kind: usize) -> String {
    let mut made = text.to_owned();
    for token in tokens(text).into_iter().rev() {
        let number = &text[token.clone()];
        if ends_with_digit(number) {
            let changed = match kind {
                0 => "9999999999".into(),
                1 => change_number(number, NEGATED),
                _ => "0".into(),
            };
            made.replace_range(token, &changed);
        }
    }
    made
}

/// What gets every kind of change in an input.
fn parts(input: &ProgramInput, keep_arguments: bool) -> Vec<Part> {
    let stdin = std::str::from_utf8(&input.stdin).unwrap_or_default();
    let arguments = if keep_arguments {
        Vec::new()
    } else {
        marked_values(input)
    };
    let texts = arguments
        .iter()
        .map(|&(index, start)| (Some((index, start)), &input.args[index][start..], start))
        .chain([(None, stdin, 0)]);
    let (mut numbers, mut words, mut parts) = (Vec::new(), Vec::new(), Vec::new());
    for (argument, text, start) in texts {
        let moved = |token: Range<usize>| start + token.start..start + token.end;
        for token in tokens(text) {
            let is_number = ends_with_digit(&text[token.clone()]);
            let found = if is_number { &mut numbers } else { &mut words };
            found.push((argument, moved(token), is_number));
        }
        if parts.len() < NUMBERS {
            parts.extend(dates(text).into_iter().take(NUMBERS).map(|at| Part::Date {
                argument,
                at: moved(at),
            }));
        }
    }
    if numbers.len() > 1 && !keep_arguments {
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
                .map(|(argument, at, is_number)| Part::Token {
                    argument,
                    at,
                    is_number,
                }),
        );
    }
    if !stdin.is_empty() {
        parts.push(Part::Lines);
    }
    parts
}

/// The arguments marked with `vary` and where the value in each starts.
fn marked_values(input: &ProgramInput) -> Vec<(usize, usize)> {
    let marked = input.vary.iter();
    marked
        .filter_map(|&index| Some((index, value_start(&input.args[index])?)))
        .collect()
}

fn ends_with_digit(token: &str) -> bool {
    token.ends_with(|last: char| last.is_ascii_digit())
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
            let made = multiply(base, self.keep_arguments, &mut self.rng);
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
}

/// `input` with one change, or `None` when nothing in it can change.
fn multiply(input: &ProgramInput, keep_arguments: bool, rng: &mut Rng) -> Option<ProgramInput> {
    let mut spots = Vec::new();
    if !keep_arguments {
        let marked = marked_values(input).into_iter();
        spots.extend(marked.map(|(index, start)| Spot::Argument(index, start)));
    }
    if !input.stdin.is_empty() {
        // As likely as all arguments together: it often holds most of the input.
        spots.extend((0..spots.len().max(1)).map(|_| Spot::Stdin));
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
            made.stdin = match String::from_utf8(made.stdin) {
                Ok(text) if rng.usize(4) == 0 => {
                    let index = rng.usize(text.split_inclusive('\n').count());
                    change_lines(&text, rng.usize(LINE_CHANGES), index)
                }
                Ok(text) => change_text(&text, rng).into_bytes(),
                Err(bytes) => change_bytes(bytes.into_bytes(), rng),
            };
        }
    }
    Some(made)
}

/// Change one number or word in `text`, or sometimes `text` as a whole.
fn change_text(text: &str, rng: &mut Rng) -> String {
    let tokens = tokens(text);
    if tokens.is_empty() || rng.usize(5) == 0 {
        return match rng.usize(6) {
            0 => String::new(),
            1 => format!(" {text}"),
            2 => format!("{text} "),
            3 => format!("{text}{text}"),
            4 => format!("{text}\""),
            _ => "abc".into(),
        };
    }
    let token = tokens[rng.usize(tokens.len())].clone();
    let mut made = text.to_owned();
    change_token(&mut made, token, rng.usize(NUMBER_CHANGES * WORD_CHANGES));
    made
}

/// Change the number or word at `at` in the way `kind` picks.
fn change_token(text: &mut String, at: Range<usize>, kind: usize) {
    let token = &text[at.clone()];
    let is_number = ends_with_digit(token);
    let is_repeated = if is_number {
        kind % NUMBER_CHANGES == NUMBER_REPEATED
    } else {
        kind % WORD_CHANGES == WORD_REPEATED
    };
    let changed = if is_repeated {
        let Some(separator) = separator(text, &at) else {
            return;
        };
        format!("{token}{separator}{token}")
    } else if is_number {
        change_number(token, kind % NUMBER_CHANGES)
    } else if kind % WORD_CHANGES == NULL
        && text[..at.start].ends_with('"')
        && text[at.end..].starts_with('"')
    {
        // In JSON, a text becomes null only without its quotes.
        text.replace_range(at.start - 1..at.end + 1, "null");
        return;
    } else {
        change_word(token, kind % WORD_CHANGES)
    };
    text.replace_range(at, &changed);
}

/// What stands between the token at `at` and the next one on its line, or else the one before.
fn separator(text: &str, at: &Range<usize>) -> Option<char> {
    let after = text[at.end..].chars().next();
    let before = text[..at.start].chars().next_back();
    let separates = |character: &char| {
        !character.is_alphanumeric() && !matches!(character, '\r' | '\n' | '"' | '\'')
    };
    after.filter(separates).or(before.filter(separates))
}

/// The numbers (`12`, `-0.5`) and words in `text`. A `-` is a sign only where a number starts,
/// so `2024-01-31` holds three numbers.
fn tokens(text: &str) -> Vec<Range<usize>> {
    let mut tokens = Vec::new();
    let mut rest = text.char_indices().peekable();
    let mut before = None;
    while let Some((start, first)) = rest.next() {
        let mut end = start + first.len_utf8();
        let mut last = first;
        let follows = |at: usize| text[at..].starts_with(|next: char| next.is_ascii_digit());
        let signed = first == '-' && follows(end) && !before.is_some_and(char::is_alphanumeric);
        if first.is_ascii_digit() || signed {
            let mut fraction = false;
            while let Some((at, next)) = rest.next_if(|&(at, next)| {
                next.is_ascii_digit() || (next == '.' && !fraction && follows(at + 1))
            }) {
                fraction |= next == '.';
                last = next;
                end = at + 1;
            }
            tokens.push(start..end);
        } else if first.is_alphabetic() {
            while let Some((at, next)) = rest.next_if(|(_, next)| next.is_alphabetic()) {
                last = next;
                end = at + next.len_utf8();
            }
            tokens.push(start..end);
        }
        before = Some(last);
    }
    tokens
}

const NUMBER_CHANGES: usize = 30;
/// The kind that gives a number twice, with the character that separates it from its neighbor.
/// Some functions split or replace only once, others every time.
const NUMBER_REPEATED: usize = 29;
/// The kind of [`change_number`] that changes the sign.
const NEGATED: usize = 1;

/// A number near `number`, or one that languages treat differently: how they round and divide,
/// how large their numbers get, and which ways to write a number they accept.
fn change_number(number: &str, kind: usize) -> String {
    let (sign, digits) = match number.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", number),
    };
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, format!(".{fraction}")),
        None => (digits, String::new()),
    };
    let step = |by: i128| {
        let width = whole.len();
        match whole
            .parse::<i128>()
            .ok()
            .and_then(|whole| whole.checked_add(by))
        {
            Some(-1) => format!("-1{fraction}"),
            Some(next) => format!("{sign}{next:0width$}{fraction}"),
            None => format!("{sign}{whole}{whole}{fraction}"),
        }
    };
    match kind {
        0 => "0".into(),
        // Division and remainder of negative numbers go down or towards zero.
        1 if sign.is_empty() => format!("-{digits}"),
        1 => digits.into(),
        // Halves are rounded up, away from zero or to even.
        2 => format!("{sign}{whole}.5"),
        // One more than 32 bits, a double without loss, and 64 bits hold.
        3 => "2147483648".into(),
        4 => "9007199254740993".into(),
        5 => "9223372036854775808".into(),
        6 => step(1),
        7 => step(-1),
        8 if fraction.is_empty() => format!("{number}.0"),
        8 => format!("{sign}{whole}"),
        9 => String::new(),
        10 => format!("{number}abc"),
        11 => format!("{number}0"),
        12 => "1".into(),
        13 => "-0".into(),
        14 => format!("{sign}0{digits}"),
        15 => format!("{sign}{whole}e3"),
        16 => format!("+{digits}"),
        17 => format!(" {number}"),
        18 => "1_000".into(),
        19 => "0x10".into(),
        20 => "NaN".into(),
        21 => "1e400".into(),
        22 => format!("{sign}{whole},5"),
        23 => ".5".into(),
        24 => "0.1".into(),
        // Exactly between two numbers with two decimals, and not quite.
        25 => "0.125".into(),
        26 => "1.005".into(),
        // A digit, but not an ASCII one.
        27 => "٣".into(),
        // One digit less: sorted as text, 95 comes after 120.
        _ => format!("{sign}{}{fraction}", &whole[..whole.len() - 1]),
    }
}

const WORD_CHANGES: usize = 15;
/// The kind that gives a word twice, as [`NUMBER_REPEATED`] does.
const WORD_REPEATED: usize = 14;
/// The kind of [`change_word`] that gives `null`.
const NULL: usize = 11;

/// A word that languages treat differently: how they count characters, change their case and
/// split at spaces.
fn change_word(word: &str, kind: usize) -> String {
    match kind {
        0 => String::new(),
        // Length 1, 2 or 4, counted in characters, UTF-16 or bytes.
        1 => format!("{word}😀"),
        2 => format!("{word}é"),
        3 => word.to_uppercase(),
        4 => word.to_lowercase(),
        // The same letter as `é`, written as two characters.
        5 => format!("{word}e\u{301}"),
        // Their other case has another length.
        6 => format!("{word}İß"),
        7 => format!("{word}\u{a0}{word}"),
        8 => format!("{word}{word}"),
        9 => word.chars().take(1).collect(),
        10 => "0".into(),
        NULL => "null".into(),
        12 => "é".into(),
        _ => "True".into(),
    }
}

const LINE_CHANGES: usize = 16;

/// Change which lines there are, how they end, or put something in line `index` that languages
/// read differently.
fn change_lines(text: &str, kind: usize, index: usize) -> Vec<u8> {
    let mut lines: Vec<_> = text.split_inclusive('\n').collect();
    let index = index.min(lines.len() - 1);
    let line = lines[index];
    let end = line.trim_end_matches(['\r', '\n']).len();
    let with = |before: &str, after: &str| {
        let (line, end) = line.split_at(end);
        format!("{before}{line}{after}{end}")
    };
    let changed;
    match kind {
        0 => return text.replace("\r\n", "\n").replace('\n', "\r\n").into(),
        1 => {
            return match text.strip_suffix('\n') {
                Some(text) => text.into(),
                None => format!("{text}\n").into(),
            };
        }
        2 => lines.insert(index, "\n"),
        3 => return Vec::new(),
        4 => drop(lines.remove(index)),
        5 => lines.insert(index, line),
        6 => lines.swap(0, index),
        7 => return format!("\u{feff}{text}").into(),
        8 => {
            changed = with("  ", "\t");
            lines[index] = &changed;
        }
        9 => {
            changed = with("\0", "");
            lines[index] = &changed;
        }
        // Some languages end a line at these too.
        10 => {
            changed = with("", "\u{2028}x\x0cx\rx");
            lines[index] = &changed;
        }
        11 => return text.replace(' ', "\t").into(),
        // More lines, so that sorting and grouping have something to do.
        12 => {
            let end = if text.ends_with('\n') { "" } else { "\n" };
            return format!("{text}{end}").repeat(8).into();
        }
        13 => lines.swap(index, index.saturating_sub(1)),
        // Longer than the buffer some programs read a line into.
        14 => {
            changed = with("", &"x".repeat(70_000));
            lines[index] = &changed;
        }
        // Not UTF-8.
        _ => return [text.as_bytes(), b"\xff"].concat(),
    }
    lines.concat().into()
}

fn change_bytes(mut bytes: Vec<u8>, rng: &mut Rng) -> Vec<u8> {
    let index = rng.usize(bytes.len());
    match rng.usize(3) {
        0 => bytes[index] ^= 1 << rng.usize(8),
        1 => bytes.truncate(index),
        _ => drop(bytes.remove(index)),
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(args: &[&str], stdin: &str) -> ProgramInput {
        ProgramInput {
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            stdin: stdin.into(),
            ..ProgramInput::default()
        }
    }

    /// Arguments of which the last may change.
    fn marked(args: &[&str], stdin: &str) -> ProgramInput {
        ProgramInput {
            vary: vec![args.len() - 1],
            ..input(args, stdin)
        }
    }

    fn made(given: &[ProgramInput], count: usize) -> Vec<ProgramInput> {
        Maker::new(given, false).take(count).collect()
    }

    #[test]
    fn made_inputs_are_new_and_the_same_every_time() {
        let given = [marked(&["2.5", "ab"], ""), input(&[], "1 2\n3\n")];
        let first = made(&given, 100);
        assert_eq!(first.len(), 100);
        assert_eq!(first, made(&given, 100));
        let unique: HashSet<_> = first.iter().chain(&given).map(hash).collect();
        assert_eq!(unique.len(), 102);
    }

    #[test]
    fn what_languages_treat_differently_is_always_tried() {
        let numbers = made(&[marked(&["7"], "")], 60);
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
            assert!(numbers.contains(&marked(&[number], "")), "{number:?}");
        }
        let words = made(&[marked(&["len", "Abc"], "")], 60);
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
            assert!(words.contains(&marked(&["len", word], "")), "{word:?}");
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
        let sum = |args: &[&str]| ProgramInput {
            vary: vec![1, 2],
            ..input(args, "")
        };
        holds(&[sum(&["sum", "3", "4"])], &sum(&["sum", "-3", "-4"]));
        // A separator that comes twice, and a number that sorts differently as text.
        holds(&[input(&[], "a=b\n")], &input(&[], "a=a=b\n"));
        holds(&[input(&[], "port=80\n")], &input(&[], "port=80=80\n"));
        holds(&[input(&[], "120 95\n")], &input(&[], "12 95\n"));
        // Dates, null in JSON, more lines and a very long one.
        holds(&[marked(&["2023-03-01"], "")], &marked(&["1900-03-01"], ""));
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
    fn only_stdin_and_marked_values_change() {
        for args in [
            &["undelete"][..],
            &["--delete", "0", "keep.txt"],
            &["--dry-run", "1"],
            &["7", "2.5"],
        ] {
            let mut given = input(args, "a 1\n");
            given.env = [("DRY_RUN".to_owned(), "1".to_owned())].into();
            for made in made(&[given.clone(), input(&["--all"], "b\n")], 150) {
                assert!(
                    made.args == given.args || made.args == ["--all"],
                    "{:?}",
                    made.args
                );
                assert_eq!(made.env.is_empty(), made.args == ["--all"]);
                assert!(made.env.is_empty() || made.env == given.env);
            }
        }
        let found = made(&[marked(&["undelete", "--dry-run", "1", "-7"], "")], 150);
        assert!(found.len() > 50);
        for made in found {
            assert_eq!(made.args[..3], ["undelete", "--dry-run", "1"]);
            assert_eq!(made.args.len(), 4);
            // A value never becomes an option.
            assert_eq!(value_start(&made.args[3]), Some(0), "{:?}", made.args);
        }
        for made in made(&[marked(&["--size=10"], "")], 60) {
            assert!(made.args[0].starts_with("--size="), "{:?}", made.args);
        }
        // Nothing to change ends the search instead of repeating it.
        assert_eq!(made(&[input(&["-v", "7"], "")], 5), []);
        assert_eq!(made(&[input(&[], "")], 5), []);
    }

    #[test]
    fn large_inputs_are_not_changed_and_none_is_made() {
        let given = [
            input(&[], &"a 1\n".repeat(100_000)),
            input(&[], &"b 2\n".repeat(20_000)),
        ];
        let mut maker = Maker::new(&given, false);
        assert_eq!(maker.too_large(), 1);
        let made: Vec<_> = maker.by_ref().take(100).collect();
        assert_eq!(made.len(), 100);
        assert!(made.iter().all(|made| made.stdin.len() <= LARGE));
        assert!(
            !made
                .iter()
                .any(|made| made.stdin.starts_with(b"a 1\na 1\na 1\n"))
        );
    }

    #[test]
    fn arguments_stay_when_they_may_name_files() {
        let given = [marked(&["--out", "report", "--n", "3"], "1\n2\n")];
        let made: Vec<_> = Maker::new(&given, true).take(80).collect();
        assert_eq!(made.len(), 80);
        assert!(made.iter().all(|made| made.args == given[0].args));
        // The same when it turns out later.
        let mut maker = Maker::new(&given, false);
        assert!(
            maker
                .by_ref()
                .take(40)
                .any(|made| made.args != given[0].args)
        );
        maker.keep_arguments();
        assert!(maker.take(40).all(|made| made.args == given[0].args));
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
        let many: Vec<_> = (100..200).map(|n| marked(&[&n.to_string()], "")).collect();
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
    fn bytes_that_are_not_text_change_too() {
        let given = ProgramInput {
            stdin: vec![0xff, 0xfe, 0x00],
            ..ProgramInput::default()
        };
        assert_eq!(made(&[given], 10).len(), 10);
    }
}
