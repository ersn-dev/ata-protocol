//! Groups differences that look alike, so one mistake is usually reported once and not once per
//! input. Looks can deceive: a group may hold two mistakes, so every member stays listed.
//!
//! Two differences look alike when the same streams differ, the programs end the same way, and
//! the first differing text is the same. When more than [`VARIANTS`] texts have one shape (the
//! same kinds of characters), the text depends on the input and they become one group.
//!
//! In stderr, what repeats the input and the names of the two program files do not count here:
//! they tell which input or program it was and not which mistake.

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    iter, mem,
    path::{Path, PathBuf},
};

use super::{End, FileChange, ProgramInput, ProgramOutput};

/// How many texts of one shape stay separate groups.
const VARIANTS: usize = 3;
/// How much of a differing text takes part in the grouping.
const COMPARED: usize = 200;
/// How much of the input is searched in an error text, and the shortest text that is.
const REPEATED: usize = 64 << 10;
const REPEATED_WORD: usize = 3;
/// How much of a differing line is shown before and after the first difference.
const BEFORE: usize = 40;
const AFTER: usize = 120;
/// How many lines are shown of output that only one side has.
const EXTRA: usize = 6;

/// One of the things a program is compared by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stream {
    /// How the program ended.
    Exit,
    /// Its stdout.
    Stdout,
    /// Its stderr.
    Stderr,
    /// The files it changed.
    Files,
}

impl Stream {
    /// The name used in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exit => "exit code",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Files => "files",
        }
    }
}

/// Differences that look alike, with the smallest input that shows them.
#[derive(Debug)]
pub struct Group {
    /// What differs.
    pub differs: Vec<Stream>,
    /// Indexes of the inputs in this group, in the order they ran.
    pub inputs: Vec<usize>,
    /// Index of the smallest input in this group.
    pub example: usize,
    /// A still smaller input that shows the same difference, found after the comparison.
    pub smaller: Option<ProgramInput>,
    /// Whether the old program did the same when it ran on the example again; `None` when it
    /// did not run again.
    pub stable: Option<bool>,
    /// Whether stderr would be the same if both program files had the same name, and nothing else
    /// differs.
    pub only_names: bool,
    /// What the old program did with the example.
    pub old: ProgramOutput,
    /// What the new program did with the example.
    pub new: ProgramOutput,
    example_size: usize,
    shape: Shape,
    texts: Texts,
    merged: bool,
}

impl Group {
    /// Whether both programs failed and only what they wrote about it to stderr differs.
    pub(super) fn is_crash_stderr(&self) -> bool {
        self.differs == [Stream::Stderr]
            && [&self.old, &self.new]
                .iter()
                .all(|output| output.end != End::Code(0))
    }
}

/// Which of the compared streams differ between two runs.
pub(super) fn differing(
    old: &ProgramOutput,
    new: &ProgramOutput,
    ignore_stderr: bool,
) -> Vec<Stream> {
    [
        (Stream::Exit, old.end != new.end),
        (Stream::Stdout, old.stdout != new.stdout),
        (Stream::Stderr, !ignore_stderr && old.stderr != new.stderr),
        (Stream::Files, old.files != new.files),
    ]
    .into_iter()
    .filter_map(|(stream, differs)| differs.then_some(stream))
    .collect()
}

/// The names under which the two programs know their own files, longest first.
#[derive(Debug, Default, Clone)]
pub(super) struct Names {
    pub(super) old: Vec<String>,
    pub(super) new: Vec<String>,
}

impl Names {
    /// What both programs wrote to stderr, with the same name for both program files.
    fn stderr(&self, old: &ProgramOutput, new: &ProgramOutput) -> (Vec<u8>, Vec<u8>) {
        (
            marked(&old.stderr, &self.old, b"<program>"),
            marked(&new.stderr, &self.new, b"<program>"),
        )
    }
}

/// What a program can repeat of an input in an error text, longest first.
fn repeated(input: &ProgramInput) -> Vec<&[u8]> {
    let mut texts: Vec<&[u8]> = input.args.iter().map(|arg| arg.as_bytes()).collect();
    let values = input.args.iter().filter_map(|arg| arg.split_once('='));
    texts.extend(values.map(|(_, value)| value.as_bytes()));
    texts.extend(input.env.values().map(|value| value.as_bytes()));
    let stdin = &input.stdin[..input.stdin.len().min(REPEATED)];
    texts.extend(stdin.split(|&byte| byte == b'\n').map(<[u8]>::trim_ascii));
    let is_part = |byte: &u8| byte.is_ascii_whitespace() || b",;:\"'()[]{}=".contains(byte);
    texts.extend(stdin.split(is_part));
    texts.retain(|text| text.len() >= REPEATED_WORD);
    texts.sort_unstable_by(|one, other| other.len().cmp(&one.len()).then(one.cmp(other)));
    texts.dedup();
    texts
}

/// `text` with `mark` where one of the `words`, longest first, stands as a word of its own.
fn marked(text: &[u8], words: &[impl AsRef<[u8]>], mark: &[u8]) -> Vec<u8> {
    let in_word = |byte: Option<&u8>| {
        byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii())
    };
    let mut result = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let inside = at > 0 && in_word(text.get(at - 1)) && in_word(text.get(at));
        let word = words.iter().map(AsRef::as_ref).find(|word| {
            let end = at + word.len();
            !inside
                && text[at..].starts_with(word)
                && !(in_word(word.last()) && in_word(text.get(end)))
        });
        match word {
            Some(word) => {
                result.extend_from_slice(mark);
                at += word.len();
            }
            None => {
                result.push(text[at]);
                at += 1;
            }
        }
    }
    result
}

/// Where a difference belongs: its shape and its texts.
fn place(
    differs: &[Stream],
    old: &ProgramOutput,
    new: &ProgramOutput,
    stderr: &(Vec<u8>, Vec<u8>),
    input: &ProgramInput,
) -> (Shape, Texts) {
    let texts = texts(differs, old, new, stderr, input);
    let shape = (
        differs.to_vec(),
        (old.end != new.end).then_some((old.end, new.end)),
        texts
            .iter()
            .map(|(old, new)| (shape(old), shape(new)))
            .collect(),
    );
    (shape, texts)
}

impl Group {
    /// Whether a difference looks like this group and not like one of the `others`.
    pub(super) fn holds(
        &self,
        others: &[Self],
        names: &Names,
        input: &ProgramInput,
        differs: &[Stream],
        old: &ProgramOutput,
        new: &ProgramOutput,
    ) -> bool {
        let (shape, texts) = place(differs, old, new, &names.stderr(old, new), input);
        shape == self.shape
            && (self.merged
                || texts == self.texts
                || !others
                    .iter()
                    .any(|other| other.shape == shape && other.texts == texts))
    }

    /// Take over the members of `other`, keeping the smaller example, the earlier on a tie.
    fn absorb(&mut self, other: Self) {
        let mut inputs = mem::take(&mut self.inputs);
        inputs.extend(other.inputs.iter().copied());
        inputs.sort_unstable();
        if (other.example_size, other.example) < (self.example_size, self.example) {
            *self = other;
        }
        self.inputs = inputs;
    }
}

/// The differing texts of one difference: for each compared place, the old and the new one.
type Texts = Vec<(String, String)>;

/// Everything two differences share when they have the same shape.
type Shape = (Vec<Stream>, Option<(End, End)>, Texts);

/// The groups of one shape: one per text, or a single one after too many texts.
#[derive(Debug)]
enum Family {
    Separate(BTreeMap<Texts, Group>),
    Merged(Box<Group>),
}

/// Collects differences while the inputs run. Holds the outputs of one example per group only.
#[derive(Debug, Default)]
pub(super) struct Groups {
    names: Names,
    families: BTreeMap<Shape, Family>,
}

impl Groups {
    pub(super) fn new(names: Names) -> Self {
        Self {
            names,
            families: BTreeMap::new(),
        }
    }

    /// Add an input whose outputs differ in `differs`.
    pub(super) fn add(
        &mut self,
        index: usize,
        input: &ProgramInput,
        differs: Vec<Stream>,
        old: ProgramOutput,
        new: ProgramOutput,
    ) {
        let stderr = self.names.stderr(&old, &new);
        let (shape, texts) = place(&differs, &old, &new, &stderr, input);
        let group = Group {
            only_names: differs == [Stream::Stderr] && stderr.0 == stderr.1,
            differs,
            inputs: vec![index],
            example: index,
            smaller: None,
            stable: None,
            old,
            new,
            example_size: input.size(),
            shape: shape.clone(),
            texts: texts.clone(),
            merged: false,
        };
        let family = self
            .families
            .entry(shape)
            .or_insert_with(|| Family::Separate(BTreeMap::new()));
        match family {
            Family::Merged(merged) => merged.absorb(group),
            Family::Separate(variants) => {
                match variants.entry(texts) {
                    Entry::Occupied(mut same) => same.get_mut().absorb(group),
                    Entry::Vacant(free) => {
                        free.insert(group);
                    }
                }
                if variants.len() > VARIANTS {
                    let merged = mem::take(variants).into_values().reduce(|mut all, one| {
                        all.absorb(one);
                        all
                    });
                    *family = Family::Merged(Box::new(merged.expect("several variants")));
                }
            }
        }
    }

    /// The groups: first those that hold one of the first `given` inputs, then most inputs
    /// first, then in the order their example ran.
    pub(super) fn finish(self, given: usize) -> Vec<Group> {
        let mut groups: Vec<_> = self
            .families
            .into_values()
            .flat_map(|family| match family {
                Family::Merged(mut group) => {
                    group.merged = true;
                    vec![*group]
                }
                Family::Separate(variants) => variants.into_values().collect(),
            })
            .collect();
        groups.sort_by_key(|group| {
            let only_made = group.inputs[0] >= given;
            (only_made, usize::MAX - group.inputs.len(), group.example)
        });
        groups
    }
}

/// The texts that tell this difference from others. When the programs end differently, what
/// they printed and wrote until then follows from that, so it counts only if stderr says nothing.
fn texts(
    differs: &[Stream],
    old: &ProgramOutput,
    new: &ProgramOutput,
    stderr: &(Vec<u8>, Vec<u8>),
    input: &ProgramInput,
) -> Texts {
    let differ = |stream| differs.contains(&stream);
    let mut texts = Vec::new();
    if differ(Stream::Stderr) {
        let repeated = repeated(input);
        // Only the start of a very long line.
        let plain = |line: &[u8]| {
            let line = &line[..line.len().min(COMPARED * 10)];
            marked(line, &repeated, b"<input>")
        };
        texts.push(if stderr.0.is_empty() || stderr.1.is_empty() {
            (presence(&stderr.0), presence(&stderr.1))
        } else {
            differing_line(&stderr.0, &stderr.1).map_or_else(Default::default, |line| {
                core(&visible(&plain(line.2)), &visible(&plain(line.3)))
            })
        });
        // Many runtimes print the error itself last, below a trace.
        let last = |stderr: &[u8]| without_quoted(visible(&plain(last_line(stderr))));
        texts.push(core(&last(&stderr.0), &last(&stderr.1)));
    }
    if differ(Stream::Exit) && differ(Stream::Stderr) {
        return texts;
    }
    if differ(Stream::Stdout) {
        texts.push(first_text(&old.stdout, &new.stdout));
    }
    if let Some((path, old, new)) = differing_files(old, new).next() {
        let path = path.to_string_lossy().into_owned();
        texts.push((path.clone(), path));
        texts.push(match both(old, new) {
            Some((old, new)) => first_text(old, new),
            None => (kind(old).to_owned(), kind(new).to_owned()),
        });
    }
    texts
}

/// The files that the programs left in different states, by path.
fn differing_files<'a>(
    old: &'a ProgramOutput,
    new: &'a ProgramOutput,
) -> impl Iterator<Item = (&'a PathBuf, Option<&'a FileChange>, Option<&'a FileChange>)> {
    let paths: BTreeSet<_> = old.files.keys().chain(new.files.keys()).collect();
    paths.into_iter().filter_map(|path| {
        let (old, new) = (old.files.get(path), new.files.get(path));
        (old != new).then_some((path, old, new))
    })
}

/// What both programs wrote into a file, when that is known.
fn both<'a>(
    old: Option<&'a FileChange>,
    new: Option<&'a FileChange>,
) -> Option<(&'a [u8], &'a [u8])> {
    let bytes = |change: Option<&'a FileChange>| change?.content()?.bytes.as_deref();
    bytes(old).zip(bytes(new))
}

fn kind(change: Option<&FileChange>) -> &'static str {
    match change {
        None => "not changed",
        Some(FileChange::Added(_)) => "added",
        Some(FileChange::Modified(_)) => "modified",
        Some(FileChange::Folder) => "a new folder",
        Some(FileChange::Link(_)) => "a link",
        Some(FileChange::Other) => "neither a file nor a folder",
        Some(FileChange::Removed) => "removed",
    }
}

/// The first file that two programs left in different states.
#[derive(Debug, PartialEq, Eq)]
pub struct FileDifference {
    /// Its path from the project folder.
    pub path: String,
    /// Where the contents first differ, when both programs wrote it and both are known.
    pub content: Option<LineDifference>,
    /// Whether a `--read-with` command shows it.
    pub by_command: bool,
    /// What the old program did with it.
    pub old: String,
    /// What the new program did with it.
    pub new: String,
}

fn shown(path: &Path) -> String {
    let path = visible(path.as_os_str().as_encoded_bytes());
    path.into_iter().collect()
}

/// What a run changed, as `git status` shows it: `M data.db, D old.txt`. At most `count` files
/// are named.
pub fn file_status(output: &ProgramOutput, count: usize) -> String {
    let files = output.files.iter().take(count).map(|(path, change)| {
        let end = if *change == FileChange::Folder {
            "/"
        } else {
            ""
        };
        format!("{} {}{end}", change.letter(), shown(path))
    });
    let mut files: Vec<_> = files.collect();
    match output.files.len() {
        0 => files.push("nothing".into()),
        all if all > count => files.push(format!("{} more", all - count)),
        _ => {}
    }
    files.join(", ")
}

/// The first file that differs between two runs, or `None` when none does.
pub fn first_file_difference(old: &ProgramOutput, new: &ProgramOutput) -> Option<FileDifference> {
    let (path, old, new) = differing_files(old, new).next()?;
    let content = both(old, new).and_then(|(old, new)| first_difference(old, new));
    let describe = |change: Option<&FileChange>| match change {
        Some(FileChange::Link(target)) => format!("a link to {}", target.display()),
        change => match change.and_then(FileChange::content) {
            Some(content) => format!("{}, {} bytes", kind(change), content.size),
            None => kind(change).to_owned(),
        },
    };
    Some(FileDifference {
        path: shown(path),
        by_command: [old, new]
            .into_iter()
            .flatten()
            .any(|change| change.content().is_some_and(|content| content.by_command)),
        content,
        old: describe(old),
        new: describe(new),
    })
}

/// The differing part of the first differing line. When one side wrote nothing at all, only
/// that counts: the other side's text is its whole output, not the difference.
fn first_text(old: &[u8], new: &[u8]) -> (String, String) {
    if old.is_empty() || new.is_empty() {
        return (presence(old), presence(new));
    }
    match differing_line(old, new) {
        Some((_, _, old, new)) => core(&visible(old), &visible(new)),
        None => Default::default(),
    }
}

fn presence(bytes: &[u8]) -> String {
    if bytes.is_empty() { "" } else { "output" }.to_owned()
}

fn last_line(bytes: &[u8]) -> &[u8] {
    bytes
        .split(|&byte| byte == b'\n')
        .rfind(|line| !line.trim_ascii().is_empty())
        .unwrap_or_default()
}

/// A line without what stands between two equal quotes: error messages repeat the input there.
fn without_quoted(line: Vec<char>) -> Vec<char> {
    let mut kept = Vec::with_capacity(line.len());
    let mut rest = &line[..];
    while let Some((&first, after)) = rest.split_first() {
        kept.push(first);
        rest = after;
        if matches!(first, '\'' | '"' | '`')
            && let Some(end) = rest.iter().rposition(|&other| other == first)
        {
            kept.push(first);
            rest = &rest[end + 1..];
        }
    }
    kept
}

/// The first line that differs: its number from 1, where it starts, and both sides with their
/// line ends. A side that has already ended is empty.
fn differing_line<'a>(old: &'a [u8], new: &'a [u8]) -> Option<(usize, usize, &'a [u8], &'a [u8])> {
    let mut old = old.split_inclusive(|&byte| byte == b'\n');
    let mut new = new.split_inclusive(|&byte| byte == b'\n');
    let (mut number, mut start) = (0, 0);
    loop {
        number += 1;
        match (old.next(), new.next()) {
            (None, None) => return None,
            (old, new) if old == new => start += old.map_or(0, <[u8]>::len),
            (old, new) => {
                let (old, new) = (old.unwrap_or_default(), new.unwrap_or_default());
                return Some((number, start, old, new));
            }
        }
    }
}

/// Whether a character cannot be seen or looks like a space without being one.
pub fn is_hidden(character: char) -> bool {
    character.is_control()
        || (character.is_whitespace() && character != ' ')
        || matches!(character, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Bytes as characters, with hidden characters and invalid UTF-8 written as escapes.
fn visible(bytes: &[u8]) -> Vec<char> {
    let mut text = Vec::new();
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            if is_hidden(character) {
                text.extend(character.escape_default());
            } else {
                text.push(character);
            }
        }
        for byte in chunk.invalid() {
            text.extend(format!("\\x{byte:02x}").chars());
        }
    }
    text
}

/// The bytes with every backslash twice.
fn doubled(bytes: &[u8]) -> Vec<u8> {
    let twice = |&byte: &u8| iter::repeat_n(byte, 1 + usize::from(byte == b'\\'));
    bytes.iter().flat_map(twice).collect()
}

/// How many characters both texts share at the start and, after that, at the end.
fn shared(old: &[char], new: &[char]) -> (usize, usize) {
    let start = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new)
        .count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    (start, end)
}

/// Both texts without what they share at the start and the end.
fn core(old: &[char], new: &[char]) -> (String, String) {
    let (start, end) = shared(old, new);
    let part = |text: &[char]| {
        text[start..text.len() - end]
            .iter()
            .take(COMPARED)
            .collect()
    };
    (part(old), part(new))
}

/// The kinds of characters in a text: runs of digits, lowercase and other letters become one
/// character each, everything else stays.
fn shape(text: &str) -> String {
    let mut shape = String::new();
    for character in text.chars() {
        let kind = match character {
            _ if character.is_numeric() => '0',
            _ if character.is_uppercase() => 'A',
            _ if character.is_alphabetic() => 'a',
            _ => character,
        };
        let is_run = matches!(kind, '0' | 'A' | 'a');
        if !(is_run && shape.ends_with(kind)) {
            shape.push(kind);
        }
    }
    shape
}

/// The first line in which two outputs differ, shortened around the difference. When one side
/// has already ended, the next few lines of the other. Control characters and bytes that are
/// not UTF-8 are written as escapes.
#[derive(Debug, PartialEq, Eq)]
pub struct LineDifference {
    /// Line number from 1.
    pub line: usize,
    /// The old side from this line; empty when its output has already ended.
    pub old: Vec<String>,
    /// The new side from this line; empty when its output has already ended.
    pub new: Vec<String>,
}

/// Where two outputs first differ, or `None` when they are equal.
pub fn first_difference(old: &[u8], new: &[u8]) -> Option<LineDifference> {
    let (all_old, all_new) = (old, new);
    let (line, start, mut old, mut new) = differing_line(old, new)?;
    if old.is_empty() || new.is_empty() {
        let extra = |all: &[u8]| {
            all[start..]
                .split_inclusive(|&byte| byte == b'\n')
                .take(EXTRA)
                .map(|line| shorten(&visible(line.strip_suffix(b"\n").unwrap_or(line)), 0))
                .collect()
        };
        return Some(LineDifference {
            line,
            old: extra(all_old),
            new: extra(all_new),
        });
    }
    // The line end matters only when it is what differs.
    if let (Some(old_text), Some(new_text)) = (old.strip_suffix(b"\n"), new.strip_suffix(b"\n")) {
        (old, new) = (old_text, new_text);
    }
    let (mut old_text, mut new_text) = (visible(old), visible(new));
    if old_text == new_text {
        // One side holds an escape such as `\\r` as text, the other the character itself.
        (old_text, new_text) = (visible(&doubled(old)), visible(&doubled(new)));
    }
    let start = shared(&old_text, &new_text).0.saturating_sub(BEFORE);
    Some(LineDifference {
        line,
        old: vec![shorten(&old_text, start)],
        new: vec![shorten(&new_text, start)],
    })
}

/// The part of a line from `start`, with a mark where something is left out.
fn shorten(text: &[char], start: usize) -> String {
    let rest = &text[start..];
    let mut shown = if start > 0 { "…" } else { "" }.to_owned();
    shown.extend(rest.iter().take(BEFORE + AFTER));
    if rest.len() > BEFORE + AFTER {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(stdout: &str) -> ProgramOutput {
        ProgramOutput {
            stdout: stdout.into(),
            stderr: Vec::new(),
            files: BTreeMap::new(),
            end: End::Code(0),
        }
    }

    fn crash(stderr: &str) -> ProgramOutput {
        ProgramOutput {
            stdout: Vec::new(),
            stderr: stderr.into(),
            files: BTreeMap::new(),
            end: End::Code(1),
        }
    }

    /// An input of this size.
    fn input(size: usize) -> ProgramInput {
        ProgramInput {
            stdin: vec![b'~'; size],
            ..ProgramInput::default()
        }
    }

    /// The input indexes and example of each group.
    fn grouped(cases: Vec<(ProgramOutput, ProgramOutput)>) -> Vec<(Vec<usize>, usize)> {
        let mut groups = Groups::default();
        for (index, (old, new)) in cases.into_iter().enumerate() {
            let input = input(old.stdout.len());
            groups.add(index, &input, differing(&old, &new, false), old, new);
        }
        let groups = groups.finish(usize::MAX);
        groups
            .into_iter()
            .map(|group| (group.inputs, group.example))
            .collect()
    }

    #[test]
    fn one_mistake_is_one_group_and_two_mistakes_stay_apart() {
        let groups = grouped(vec![
            (output("total: 10.0\n"), output("total: 10\n")),
            (output("name: None\n"), output("name: null\n")),
            (output("sum 7.0\n"), output("sum 7\n")),
            (output("ok: True\n"), output("ok: true\n")),
        ]);
        assert_eq!(groups, [(vec![0, 2], 2), (vec![1], 1), (vec![3], 3)]);
    }

    #[test]
    fn texts_that_depend_on_the_input_become_one_group() {
        let case = |n: usize| (output(&format!("{n}5\n")), output(&format!("{}5\n", n + 1)));
        assert_eq!(grouped((1..4).map(case).collect()).len(), 3);
        let many = grouped((1..7).map(case).collect());
        assert_eq!(many, [((0..6).collect::<Vec<_>>(), 0)]);
    }

    #[test]
    fn crashes_are_told_apart_by_their_last_error_line() {
        let trace = |error: &str| crash(&format!("Traceback:\n  line 3\n{error}\n"));
        let groups = grouped(vec![
            (output("1 2 3\n"), trace("KeyError: 'x'")),
            (output("4\n"), trace("KeyError: 'x'")),
            (output("5 five\n"), trace("ZeroDivisionError")),
            // The quoted part is the input, whatever quotes it holds itself.
            (output("7 7 7 7\n"), trace("KeyError: '7'\"'")),
        ]);
        assert_eq!(groups, [(vec![0, 1, 3], 1), (vec![2], 2)]);
    }

    #[test]
    fn error_texts_that_repeat_the_input_are_one_group() {
        let mut groups = Groups::default();
        let inputs = [
            "apple pie",
            "7 of 9",
            "x-ray vision, 3 beams",
            "a_b",
            "zebra!?",
            "Üben",
        ];
        for (index, text) in inputs.into_iter().enumerate() {
            let input = ProgramInput {
                args: vec!["--word".into(), format!("--at={text}")],
                stdin: format!("{text}\n").into(),
                ..ProgramInput::default()
            };
            let (old, new) = (
                crash(&format!("cannot parse {text}\nhelp: see --help\n")),
                crash(&format!("parse error at {text}\nhelp: see --help\n")),
            );
            groups.add(index, &input, vec![Stream::Stderr], old, new);
        }
        // Another mistake stays another group.
        let (old, new) = (crash("no such file\n"), crash("file is missing\n"));
        groups.add(6, &input(1), vec![Stream::Stderr], old, new);
        let groups = groups.finish(9);
        let members: Vec<_> = groups.iter().map(|group| group.inputs.len()).collect();
        assert_eq!(members, [6, 1]);
        assert!(!groups[0].only_names);
    }

    #[test]
    fn the_names_of_the_program_files_do_not_split_groups() {
        let names = |names: [&str; 3]| names.map(str::to_owned).to_vec();
        let mut groups = Groups::new(Names {
            old: names(["/p/src/old.py", "src/old.py", "old.py"]),
            new: names(["/p/port/new.py", "port/new.py", "new.py"]),
        });
        let trace = |path: &str, name: &str, line: usize, error: &str| {
            crash(&format!(
                "  File \"{path}\", line {line}\n{name}: {error}\n"
            ))
        };
        let (old, new) = (("/p/src/old.py", "old.py"), ("/p/port/new.py", "new.py"));
        for (index, error) in ["bad date", "too old", "empty"].into_iter().enumerate() {
            let (old, new) = (trace(old.0, old.1, 3, error), trace(new.0, new.1, 3, error));
            groups.add(index, &input(1), vec![Stream::Stderr], old, new);
        }
        // `gold.py` is another file.
        let (one, other) = (crash("gold.py: bad\n"), crash("silver.py: bad\n"));
        groups.add(3, &input(1), vec![Stream::Stderr], one, other);
        let groups = groups.finish(9);
        assert_eq!(groups[0].inputs, [0, 1, 2]);
        assert!(groups[0].only_names && !groups[1].only_names);
        assert_eq!(groups[1].texts[0], ("gold".into(), "silver".into()));
    }

    #[test]
    fn a_group_names_everything_that_differs() {
        let mut groups = Groups::default();
        let (old, new) = (output("a"), crash("bad\n"));
        groups.add(
            0,
            &input(1),
            differing(&old, &new, false),
            old.clone(),
            new.clone(),
        );
        let groups = groups.finish(1);
        assert_eq!(
            groups[0].differs,
            [Stream::Exit, Stream::Stdout, Stream::Stderr]
        );
        assert_eq!(differing(&old, &new, true), [Stream::Exit, Stream::Stdout]);
    }

    #[test]
    fn a_group_holds_what_looks_like_it_and_not_like_another() {
        let mut groups = Groups::default();
        for (index, (old, new)) in [("a None", "a null"), ("True", "true"), ("2", "3")]
            .into_iter()
            .enumerate()
        {
            groups.add(
                index,
                &input(1),
                vec![Stream::Stdout],
                output(old),
                output(new),
            );
        }
        let groups = groups.finish(3);
        let holds = |group: usize, old, new| {
            groups[group].holds(
                &groups,
                &Names::default(),
                &input(1),
                &[Stream::Stdout],
                &output(old),
                &output(new),
            )
        };
        assert!(holds(0, "None", "null"));
        assert!(!holds(0, "True", "true"));
        assert!(holds(2, "4", "5"));
        assert!(!holds(2, "4", ""));
    }

    #[test]
    fn groups_with_a_given_input_come_first() {
        let mut groups = Groups::default();
        for (index, text) in ["same", "x", "1", "1"].into_iter().enumerate().skip(1) {
            groups.add(
                index,
                &input(1),
                vec![Stream::Stdout],
                output(text),
                output("?"),
            );
        }
        let order: Vec<_> = groups.finish(2).into_iter().map(|g| g.inputs).collect();
        assert_eq!(order, [vec![1], vec![2, 3]]);
    }

    #[test]
    fn the_first_difference_is_shown_with_its_line() {
        let show = |old: &[u8], new: &[u8]| {
            let found = first_difference(old, new).unwrap();
            (found.line, found.old, found.new)
        };
        let some = |text: &str| vec![text.to_owned()];
        assert_eq!(show(b"a\nb\n", b"a\nc\n"), (2, some("b"), some("c")));
        // A missing or different line end is visible.
        assert_eq!(show(b"a\n", b"a"), (1, some("a\\n"), some("a")));
        assert_eq!(show(b"a\r\n", b"a\n"), (1, some("a\\r"), some("a")));
        // An escape that is text differs from the character.
        assert_eq!(show(b"a\\r\n", b"a\r\n"), (1, some("a\\\\r"), some("a\\r")));
        let (_, old, new) = show("\u{feff}a\u{a0}b".as_bytes(), b"a b");
        assert_eq!((old, new), (some("\\u{feff}a\\u{a0}b"), some("a b")));
        // A side that ended is not an empty line.
        assert_eq!(show(b"a\nb\n", b"a\n"), (2, some("b"), vec![]));
        let trace = "1\n2\n3\n4\n5\n6\n7\n8\n";
        assert_eq!(
            show(b"", trace.as_bytes()).2,
            ["1", "2", "3", "4", "5", "6"]
        );
        assert_eq!(show(b"\n", b"x\n"), (1, some(""), some("x")));
        assert_eq!(
            show(b"\xff\x1b[1m", b"?"),
            (1, some("\\xff\\u{1b}[1m"), some("?"))
        );
        assert_eq!(first_difference(b"same", b"same"), None);

        let long = |end: &str| format!("{}{end}{}", "x".repeat(500), "y".repeat(500));
        let (_, old, _) = show(long("1").as_bytes(), long("2").as_bytes());
        let old = &old[0];
        assert!(old.starts_with("…xxx") && old.ends_with("yyy…") && old.contains("x1y"));
        assert_eq!(old.chars().count(), BEFORE + AFTER + 2);
    }
}
