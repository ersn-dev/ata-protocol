//! Groups differences that look alike, so one mistake is usually reported once and not once per
//! input. Looks can deceive: a group may hold two mistakes, so every member stays listed.
//!
//! Two differences look alike when the same streams differ, the programs end the same way, and
//! the first differing text is the same. When more than [`VARIANTS`] texts have one shape (the
//! same kinds of characters), the text depends on the input and they become one group.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    mem,
};

use super::{End, ProgramOutput};

/// How many texts of one shape stay separate groups.
const VARIANTS: usize = 3;
/// How much of a differing text takes part in the grouping.
const COMPARED: usize = 200;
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
}

impl Stream {
    /// The name used in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exit => "exit code",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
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
    /// What the old program did with the example.
    pub old: ProgramOutput,
    /// What the new program did with the example.
    pub new: ProgramOutput,
    example_size: usize,
}

impl Group {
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
pub(super) struct Groups(BTreeMap<Shape, Family>);

impl Groups {
    /// Add an input of `size` whose outputs differ.
    pub(super) fn add(
        &mut self,
        index: usize,
        size: usize,
        old: ProgramOutput,
        new: ProgramOutput,
    ) {
        let differs: Vec<_> = [
            (Stream::Exit, old.end != new.end),
            (Stream::Stdout, old.stdout != new.stdout),
            (Stream::Stderr, old.stderr != new.stderr),
        ]
        .into_iter()
        .filter_map(|(stream, differs)| differs.then_some(stream))
        .collect();
        let texts = texts(&differs, &old, &new);
        let shape = (
            differs.clone(),
            (old.end != new.end).then_some((old.end, new.end)),
            texts
                .iter()
                .map(|(old, new)| (shape(old), shape(new)))
                .collect(),
        );
        let group = Group {
            differs,
            inputs: vec![index],
            example: index,
            old,
            new,
            example_size: size,
        };
        let family = self
            .0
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

    /// The groups, most inputs first, then in the order their example ran.
    pub(super) fn finish(self) -> Vec<Group> {
        let mut groups: Vec<_> = self
            .0
            .into_values()
            .flat_map(|family| match family {
                Family::Merged(group) => vec![*group],
                Family::Separate(variants) => variants.into_values().collect(),
            })
            .collect();
        groups.sort_by_key(|group| (usize::MAX - group.inputs.len(), group.example));
        groups
    }
}

/// The texts that tell this difference from others. When the programs end differently, what
/// they printed until then follows from that, so stdout counts only if stderr says nothing.
fn texts(differs: &[Stream], old: &ProgramOutput, new: &ProgramOutput) -> Texts {
    let differ = |stream| differs.contains(&stream);
    let mut texts = Vec::new();
    if differ(Stream::Stderr) {
        texts.push(first_text(&old.stderr, &new.stderr));
        // Many runtimes print the error itself last, below a trace.
        let (old, new) = (last_line(&old.stderr), last_line(&new.stderr));
        texts.push(core(&visible(old), &visible(new)));
    }
    if differ(Stream::Stdout) && !(differ(Stream::Exit) && differ(Stream::Stderr)) {
        texts.push(first_text(&old.stdout, &new.stdout));
    }
    texts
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

/// Bytes as characters, with control characters and invalid UTF-8 written as escapes.
fn visible(bytes: &[u8]) -> Vec<char> {
    let mut text = Vec::new();
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            if character.is_control() {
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
    let (old_text, new_text) = (visible(old), visible(new));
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
            end: End::Code(0),
        }
    }

    fn crash(stderr: &str) -> ProgramOutput {
        ProgramOutput {
            stdout: Vec::new(),
            stderr: stderr.into(),
            end: End::Code(1),
        }
    }

    /// The input indexes and example of each group.
    fn grouped(cases: Vec<(ProgramOutput, ProgramOutput)>) -> Vec<(Vec<usize>, usize)> {
        let mut groups = Groups::default();
        for (index, (old, new)) in cases.into_iter().enumerate() {
            let size = old.stdout.len();
            groups.add(index, size, old, new);
        }
        let groups = groups.finish();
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
        ]);
        assert_eq!(groups, [(vec![0, 1], 1), (vec![2], 2)]);
    }

    #[test]
    fn a_group_names_everything_that_differs() {
        let mut groups = Groups::default();
        groups.add(0, 1, output("a"), crash("bad\n"));
        let groups = groups.finish();
        assert_eq!(
            groups[0].differs,
            [Stream::Exit, Stream::Stdout, Stream::Stderr]
        );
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
