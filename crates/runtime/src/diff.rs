//! `ata diff`: run two programs on the same inputs and group where they differ. The result helps
//! while writing and is never gate evidence.
//!
//! - `session`: the same with the commands, options and inputs of the migration in a project.
//! - `recording`: the new program against what was recorded, for a manifest that ATA did not write.
//! - `copies`: a copy of the project folder per run, and which files the run changed.
//! - `input`: the two command lines and the inputs, from a folder of samples or JSON lines.
//! - `group`: where two outputs first differ, and which differences look alike.
//! - `multiply`: new inputs made from the given ones. `shrink`: a smaller input per group.
//! - `kept`: what in the given inputs never changed. `reader`: files shown by a command.

mod copies;
mod group;
mod input;
mod kept;
mod multiply;
mod reader;
mod recording;
mod session;
mod shrink;

pub use copies::{Content, FileChange, FileChanges};
pub(crate) use copies::{inside, leaves};
pub use group::{
    FileDifference, Group, LineDifference, Stream, file_status, first_difference,
    first_file_difference, is_hidden,
};
pub(crate) use input::{Program, join, read_input, split, text_or_bytes, value_start};
pub use input::{ProgramInput, read_inputs, read_samples};
pub(crate) use kept::describe_literal;
pub(crate) use reader::{check_reader, database_of, matches};
pub use recording::{RecordingDiff, RecordingGroup};
pub use session::{SessionDiffRequest, diff_session};

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, mem,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ata_host::{
    MAX_MEMORY_MB, ProgramRun, exit_code, memory_bytes_of_mb, run_program, total_memory_bytes,
};
use ata_types::api::{ApiError, ErrorCode};

use crate::{
    final_report::propose_ignoring_stderr,
    generator::{COUNT_ENV, SEED_ENV},
    proposals::OptionProposal,
};
use copies::{Copies, ProjectCopy};
use group::{Groups, Names, differing};
use multiply::Maker;
use reader::Reader;

/// Bound on each captured stream; an input whose output exceeds it is not compared. Also how
/// much of the files that a run writes is kept to show it; larger ones are compared by digest.
pub(crate) const MAX_CAPTURE: usize = 4 << 20;
/// For how many groups a smaller input is searched, how many inputs are tried for each, and
/// how long all of it may take.
const SHRUNK_GROUPS: usize = 5;
const SHRINK_TRIES: usize = 60;
const SHRINK_TIME: Duration = Duration::from_secs(20);

/// How many inputs run at once when the request names no number.
const JOBS: usize = 8;
/// How many inputs per job are compared before the next ones are made.
const PART: usize = 4;
/// How many inputs are made when an input is marked and the request names no number, and how many
/// a generator is asked for then.
const EXTRA: usize = 100;
/// Folders in which changes do not count: Git's, ATA's, installed packages and caches.
pub(crate) const IGNORED: [&str; 9] = [
    ".git",
    ".ata",
    ".venv",
    "node_modules",
    "__pycache__",
    ".cache",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
];
/// For how many groups the old program runs again, to see whether its output is stable.
const REPEATED_GROUPS: usize = 10;

/// Two programs to run on the same inputs.
#[derive(Debug)]
pub struct DiffRequest {
    /// Command line of the program that defines the behavior.
    pub old: String,
    /// Command line of the program that must behave the same.
    pub new: String,
    /// The project folder. Each run gets a copy of it to run in.
    pub directory: PathBuf,
    /// What each program is given, one run per input and side.
    pub inputs: Vec<ProgramInput>,
    /// Bound on each run.
    pub timeout: Duration,
    /// Memory limit for each run, in MiB (`0` turns it off).
    pub memory_mb: u64,
    /// Command lines of programs that print more inputs, one per line. Each gets the number of
    /// inputs wanted as its last argument.
    pub generators: Vec<String>,
    /// How many inputs to make from the given ones, and to ask each generator for. With 0 only the
    /// given inputs run, once per program: nothing is repeated or made smaller. `None` for 100
    /// whenever any given input has a variable spot or a generator is present.
    pub extra: Option<usize>,
    /// Whether a difference in stderr alone counts as the same.
    pub ignore_stderr: bool,
    /// How many inputs run at once; `None` for as many as the machine has cores, at most 8.
    pub jobs: Option<usize>,
    /// Files and folders in the project folder whose changes do not count.
    pub ignore_files: Vec<PathBuf>,
    /// `PATTERN=COMMAND`: files of which not the bytes are compared but what a command shows.
    pub readers: Vec<String>,
}

/// How a program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum End {
    /// It exited with this code.
    Code(i64),
    /// A POSIX signal ended it.
    Signal(i32),
    /// It was stopped after this many seconds.
    TimedOut(u64),
    /// It exceeded the memory limit, in MiB.
    MemoryLimit(u64),
}

/// What one run of a program did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramOutput {
    /// Bytes written to stdout.
    pub stdout: Vec<u8>,
    /// Bytes written to stderr.
    pub stderr: Vec<u8>,
    /// What it changed in the project folder.
    pub files: FileChanges,
    /// How it ended.
    pub end: End,
}

/// The comparison of two programs. Every input is the same, different or not checked.
#[derive(Debug, Default)]
pub struct DiffReport {
    /// The inputs, in the order they ran: the given ones, those from generators, then the ones
    /// made from the given ones.
    pub inputs: Vec<ProgramInput>,
    /// How many of the inputs were given.
    pub given: usize,
    /// How many of the inputs came from generators.
    pub generated: usize,
    /// The part of the migration whose recorded inputs were given; `None` without a migration.
    pub part: Option<String>,
    /// How many recorded inputs did not run, because they are not one run of a program.
    pub skipped: usize,
    /// What to know about the migration, in whole sentences.
    pub remarks: Vec<String>,
    /// How many inputs gave the same output and ending on both sides.
    pub same: usize,
    /// The differences that look alike, most frequent first.
    pub groups: Vec<Group>,
    /// Inputs without a result on both sides: their index and why.
    pub not_checked: Vec<(usize, String)>,
    /// Whether the old program failed on every input it finished.
    pub old_always_failed: bool,
    /// Whether the new program failed on every input, although the old one did not.
    pub new_always_failed: bool,
    /// What was changed in the project folder itself while the programs ran in copies of it.
    pub changed_in_project: Vec<String>,
    /// The same for what `--ignore-file` leaves out.
    pub ignored_in_project: Vec<String>,
    /// Patterns of `--read-with` for which no program changed a file.
    pub unused_readers: Vec<String>,
    /// How many given inputs were too large to make others from.
    pub too_large: usize,
    /// On how many inputs stderr differed, when that was not counted.
    pub stderr_ignored: Option<usize>,
    /// How many made inputs were dropped because the old program gave no result.
    pub dropped: usize,
    /// Whether inputs were to be made from the given ones.
    pub wanted_more: bool,
    /// Indexes of given inputs that hold a value or a stdin ATA may not change. Of inputs that
    /// differ only in what ATA may change, the first.
    pub never_changed: Vec<usize>,
    /// Whether ATA may change something in a given input.
    pub marked: bool,
    /// Arguments of the given inputs that name something beside the project folder, where the
    /// copies have nothing.
    pub outside: Vec<String>,
    /// What the compared inputs used.
    pub tried: Tried,
    /// Project-relative file paths changed by runs, including ignored and `--read-with` files.
    pub(crate) observed_files: BTreeSet<String>,
    /// Contract proposals opened for newly seen paths matching saved options.
    pub proposals: Vec<OptionProposal>,
    /// The comparison with a recording, for a manifest that ATA did not write. The inputs and the
    /// groups are then in here, and what only two commands have stays empty.
    pub recording: Option<RecordingDiff>,
}

/// What the compared inputs used, so that what is missing can be seen.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tried {
    /// Whether an input had something on stdin.
    pub stdin: bool,
    /// Whether an input had an argument that is not an option.
    pub arguments: bool,
    /// The options in the inputs and in the command of the old program.
    pub options: BTreeSet<String>,
    /// The environment variables the inputs set.
    pub variables: BTreeSet<String>,
}

impl Tried {
    pub(crate) fn add(&mut self, input: &ProgramInput) {
        self.stdin |= !input.stdin.is_empty();
        for argument in &input.args {
            match input::option_name(argument) {
                Some(name) => drop(self.options.insert(name.to_owned())),
                None => self.arguments = true,
            }
        }
        self.variables.extend(input.env.keys().cloned());
    }
}

impl fmt::Display for Tried {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let given = match (self.stdin, self.arguments) {
            (true, true) => "stdin, arguments",
            (true, false) => "stdin",
            (false, true) => "arguments",
            (false, false) => "no arguments and nothing on stdin",
        };
        let names = |names: &BTreeSet<String>| match names.len() {
            0 => "none".to_owned(),
            _ => names.iter().cloned().collect::<Vec<_>>().join(", "),
        };
        let (options, variables) = (names(&self.options), names(&self.variables));
        write!(out, "{given}. Options: {options}. Variables: {variables}.")
    }
}

/// How the values that ATA may change are marked.
const MARK: &str = r#"{"args":["round",{"vary":"2.5"}],"stdin":{"vary":"a 1\n"}}"#;
/// How many of the inputs that never changed are named in a note.
const NAMED: usize = 5;

/// What a comparison says as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every input was checked and none differs.
    NoDifference,
    /// At least one input differs.
    Difference,
    /// No input differs, but at least one was not checked or the project itself changed.
    NotChecked,
}

impl DiffReport {
    /// How many inputs differ.
    pub fn different(&self) -> usize {
        match &self.recording {
            Some(recording) => recording.different,
            None => self.groups.iter().map(|group| group.inputs.len()).sum(),
        }
    }

    /// The overall result. An unchecked input never counts as a match, and nothing does when the
    /// project itself changed: the programs may not have run on what it was.
    pub fn verdict(&self) -> Verdict {
        let recording = self.recording.as_ref();
        if !self.groups.is_empty() || recording.is_some_and(|found| !found.groups.is_empty()) {
            Verdict::Difference
        } else if !self.not_checked.is_empty()
            || !self.changed_in_project.is_empty()
            || !self.outside.is_empty()
            || self.skipped > 0
            || recording.is_some_and(|found| found.unasked > 0)
        {
            Verdict::NotChecked
        } else {
            Verdict::NoDifference
        }
    }

    /// Whether nothing differs only because both programs failed on every input.
    pub fn both_always_failed(&self) -> bool {
        self.old_always_failed && self.verdict() == Verdict::NoDifference
    }

    /// Whether the input at `index` came from a generator.
    pub fn is_generated(&self, index: usize) -> bool {
        (self.given..self.given + self.generated).contains(&index)
    }

    /// The smallest input known to show the differences of `group`.
    pub fn example<'a>(&'a self, group: &'a Group) -> &'a ProgramInput {
        group
            .smaller
            .as_ref()
            .unwrap_or(&self.inputs[group.example])
    }

    /// What this comparison does not say.
    pub fn notes(&self) -> Vec<String> {
        if let Some(recording) = &self.recording {
            let mut notes = recording.notes();
            notes.extend(self.remarks.iter().cloned());
            return notes;
        }
        let mut notes = vec![
            "Only these inputs were compared, and not what the programs do outside the project folder.".to_owned(),
        ];
        let mut note = |text: &str| notes.push(text.to_owned());
        if let Some(count) = self.stderr_ignored.filter(|&count| count > 0) {
            note(&format!(
                "stderr differed on {count} of the inputs and was not counted."
            ));
        }
        if !self.outside.is_empty() {
            let named = self.outside.iter().take(NAMED).cloned();
            note(&format!(
                "The programs could not see what these arguments name, because it is outside the project folder: {}. Write the full path.",
                named.collect::<Vec<_>>().join(", ")
            ));
        }
        if self.skipped > 0 {
            note(&format!(
                "{} of the recorded inputs did not run, because they are more than one run of a program.",
                self.skipped
            ));
        }
        if self.dropped > 0 {
            note(&format!(
                "{} made inputs were dropped, because the old program gave no result for them or its files could not be read.",
                self.dropped
            ));
        }
        if self.wanted_more && !self.never_changed.is_empty() {
            let named = self.never_changed.iter().take(NAMED);
            let named: Vec<_> = named
                .map(|&index| kept::describe(&self.inputs[index]))
                .collect();
            let more = match self.never_changed.len().saturating_sub(NAMED) {
                0 => String::new(),
                more => format!("; {more} more, see --json"),
            };
            note(&format!(
                "Never changed, apart from what … stands for: {}{more}. Where another value can do no harm, mark it, as in {MARK}",
                named.join("; ")
            ));
        }
        if !self.changed_in_project.is_empty() {
            let named = self.changed_in_project.iter().take(NAMED).cloned();
            let more = match self.changed_in_project.len().saturating_sub(NAMED) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            note(&format!(
                "These files changed in the project folder itself while the programs ran in copies of it: {}{more}. Either you or another tool did that, or a program that knows their full path. ATA made no more inputs after that.",
                named.collect::<Vec<_>>().join(", ")
            ));
        }
        if !self.ignored_in_project.is_empty() {
            let named = self.ignored_in_project.iter().take(NAMED).cloned();
            note(&format!(
                "These files are left out with --ignore-file, but they changed in the project folder during the runs: {}. Programs that read them may differ because of that.",
                named.collect::<Vec<_>>().join(", ")
            ));
        }
        if self.too_large > 0 {
            note(&format!(
                "{} given inputs are too large to make others from.",
                self.too_large
            ));
        }
        let unstable = self
            .groups
            .iter()
            .filter(|group| group.stable == Some(false));
        let unstable = unstable.count();
        if unstable > 0 {
            note(&format!(
                "{unstable} of the groups may not be real: the old program gave another output when it ran again on the same input."
            ));
        }
        if self.groups.iter().any(|group| group.only_names) {
            note(
                "In one of the groups only the names of the two program files differ in stderr. If that does not matter: --ignore-stderr",
            );
        }
        if let Some(hint) = self.groups.iter().find_map(file_hint) {
            note(&hint);
        }
        if !self.unused_readers.is_empty() {
            note(&format!(
                "--read-with {} was not used: no program wrote such a file.",
                self.unused_readers.join(", ")
            ));
        }
        if self.groups.iter().any(|group| group.inputs.len() > 1) {
            note(
                "Only the first differing line is shown, and one group can hold more than one mistake. --json lists every input of a group.",
            );
        }
        if self.both_always_failed() {
            note("Both programs failed on every input, in the same way.");
        } else if self.old_always_failed {
            note("The old program failed on every input. Check its command and the inputs.");
        } else if self.new_always_failed {
            note("The new program failed on every input. Check its command.");
        }
        notes.extend(self.remarks.iter().cloned());
        notes
    }

    /// What to do next.
    pub fn next(&self) -> String {
        if let Some(recording) = &self.recording {
            let part = self.part.as_deref().unwrap_or_default();
            return recording.next(part, self.verdict());
        }
        let go_on = match &self.part {
            Some(part) => format!("run the final check: ata --final {part}"),
            None => "continue with the next part".to_owned(),
        };
        match self.verdict() {
            Verdict::NoDifference if self.old_always_failed => {
                "check the commands and the inputs, or add an input that works"
            }
            Verdict::NoDifference if !self.marked && !self.never_changed.is_empty() => {
                let again = match self.part {
                    Some(_) => "add it with ata add FILE and run ata diff again",
                    None => "run it again with --extra 300",
                };
                return format!(
                    "mark what can do no harm whatever stands there, as in {MARK}, and {again} to try other values, or {go_on}"
                );
            }
            Verdict::NoDifference if !self.wanted_more => {
                return format!(
                    "run it again with --extra 300 to try more inputs made from these, or {go_on}"
                );
            }
            Verdict::NoDifference => {
                let how = self.part.as_ref().map_or("", |_| " with ata add FILE");
                return format!("add other inputs{how}, or {go_on}");
            }
            Verdict::Difference
                if self.groups.iter().any(|group| group.stable == Some(false))
                    && self.groups.iter().all(|group| group.stable != Some(true)) =>
            {
                "make the old program give the same output every time, for example with a fixed date or seed"
            }
            Verdict::Difference => match &self.part {
                Some(part) if self.groups.iter().all(Group::is_crash_stderr) => {
                    return stderr_next(part);
                }
                _ => "fix the new program, then run the same command again",
            },
            Verdict::NotChecked if !self.changed_in_project.is_empty() => {
                "if you or another tool changed these files, run the same command again; if the programs did, make them use paths from the project folder"
            }
            Verdict::NotChecked if !self.outside.is_empty() => {
                "write these paths in full, then run the same command again"
            }
            Verdict::NotChecked if self.not_checked.is_empty() => {
                let part = self.part.as_deref().unwrap_or_default();
                return format!("the inputs that did not run are more than one run of a program; the final check runs them too: ata --final {part}");
            }
            Verdict::NotChecked => {
                "change what kept these inputs from being checked, then run the same command again"
            }
        }
        .to_owned()
    }
}

/// The next step when only stderr of runs that both failed differs.
fn stderr_next(part: &str) -> String {
    format!(
        "if the two programs must fail with the same text, fix the new one; otherwise {}",
        propose_ignoring_stderr(part)
    )
}

/// The option that helps when the first differing file of `group` need not be the same in every
/// byte.
fn file_hint(group: &Group) -> Option<String> {
    let found = first_file_difference(&group.old, &group.new)?;
    let path = Path::new(&found.path);
    // Beside the project nothing can be left out.
    if found.path.starts_with("..") {
        return None;
    }
    let (old, new) = (group.old.files.get(path), group.new.files.get(path));
    let both = old
        .and_then(FileChange::content)
        .zip(new.and_then(FileChange::content));
    if found.by_command {
        // Both were read, and there was too much to keep.
        return (both.is_some() && found.content.is_none()).then(|| {
            format!(
                "The command of --read-with shows too much of {} to say where it differs. Let it show less, such as one table.",
                found.path
            )
        });
    }
    let database = match database_of(path) {
        Some(database) => Some(database.to_string_lossy().into_owned()),
        None => both
            .is_some_and(|(old, new)| old.is_database || new.is_database)
            .then(|| found.path.clone()),
    };
    // The first `=` ends the name.
    let pattern = |path: &str| path.replace('=', "*");
    if let Some(database) = database {
        return Some(format!(
            "{database} is a SQLite database, and the same rows can be stored in other bytes. Compare what it holds: --read-with \"{}=sqlite3 {{}} .dump\"",
            pattern(&database)
        ));
    }
    if found.path.ends_with(".json") {
        return both.map(|_| {
            format!(
                "Files are compared byte by byte. If spaces and the order of names do not matter in {}: --read-with \"{}=jq -S . {{}}\"",
                found.path,
                pattern(&found.path)
            )
        });
    }
    // A database that only one of them wrote, or a file that one of them removed, is no log.
    let matters = [old, new].into_iter().flatten().any(|change| {
        *change == FileChange::Removed
            || change.content().is_some_and(|content| content.is_database)
    });
    (!matters).then(|| {
        format!(
            "Files are compared byte by byte. If {0} is a log or a cache, leave it out: --ignore-file {0}",
            found.path
        )
    })
}

/// The outputs of one input that both programs finished.
struct Compared {
    differs: Vec<Stream>,
    old: ProgramOutput,
    new: ProgramOutput,
}

/// Why an input has no comparison.
enum Missing {
    Old(String),
    New(String),
}

/// What became of one input.
type Outcome = Result<Compared, Missing>;

struct Programs {
    old: Program,
    new: Program,
    copies: Copies,
    ignore_stderr: bool,
    memory_mb: u64,
    names: Names,
}

impl Programs {
    /// Run both programs on one input, the old one first. Both run at the same path, one after
    /// the other, each in the project as it was at the start.
    fn compare(&self, input: &ProgramInput, timeout: Duration) -> Outcome {
        self.copies
            .lend(|copy| self.compare_in(copy, input, timeout))
    }

    fn compare_in(
        &self,
        copy: &mut ProjectCopy,
        input: &ProgramInput,
        timeout: Duration,
    ) -> Outcome {
        let copies = &self.copies;
        let old = self.old.run(copies, copy, input, timeout, self.memory_mb);
        let old = old.map_err(Missing::Old)?;
        match old.end {
            End::Code(_) => {}
            End::TimedOut(seconds) => {
                return Err(Missing::Old(format!(
                    "the old program did not finish within {seconds} s"
                )));
            }
            End::MemoryLimit(mb) => {
                return Err(Missing::Old(format!(
                    "the old program exceeded the memory limit ({mb} MiB)"
                )));
            }
            End::Signal(signal) => {
                return Err(Missing::Old(format!(
                    "the old program was stopped by signal {signal}"
                )));
            }
        }
        let new = self.new.run(copies, copy, input, timeout, self.memory_mb);
        let new = new.map_err(Missing::New)?;
        Ok(Compared {
            differs: differing(&old, &new, self.ignore_stderr),
            old,
            new,
        })
    }

    /// Make copies for `count` more inputs, of which one takes as long as `run`. Returns how many
    /// inputs can run at once.
    fn provide(&mut self, asked: Option<usize>, count: usize, run: Duration) -> usize {
        let jobs = asked.unwrap_or_else(|| {
            let cores = thread::available_parallelism().map_or(1, |cores| cores.get());
            let cap = default_jobs(cores, total_memory_bytes(), self.memory_mb);
            cap.min(worthwhile(count, run, self.copies.effort))
        });
        self.copies.provide(jobs.min(count))
    }

    /// Run the inputs, `jobs` at a time. The outcomes are in the order of the inputs.
    fn compare_all(&self, inputs: &[ProgramInput], timeout: Duration, jobs: usize) -> Vec<Outcome> {
        let next = AtomicUsize::new(0);
        let outcomes = Mutex::new(Vec::with_capacity(inputs.len()));
        thread::scope(|scope| {
            for _ in 0..jobs.min(inputs.len()) {
                scope.spawn(|| {
                    while let Some((index, input)) = {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        inputs.get(index).map(|input| (index, input))
                    } {
                        let outcome = self.compare(input, timeout);
                        let mut outcomes = outcomes.lock().expect("no run panics");
                        outcomes.push((index, outcome));
                    }
                });
            }
        });
        let mut outcomes = outcomes.into_inner().expect("no run panics");
        outcomes.sort_unstable_by_key(|&(index, _)| index);
        outcomes.into_iter().map(|(_, outcome)| outcome).collect()
    }

    /// A smaller input for one of the groups and what the programs do with it.
    fn smaller(
        &self,
        groups: &[Group],
        group: &Group,
        start: &ProgramInput,
        timeout: Duration,
        deadline: Instant,
    ) -> Option<(ProgramInput, ProgramOutput, ProgramOutput)> {
        let mut found = None;
        let smaller = shrink::shrink(start.clone(), SHRINK_TRIES, |input| {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let run = self.compare(input, timeout.min(left));
            let Ok(run) = run else {
                return Some(false);
            };
            let same = group.holds(groups, &self.names, input, &run.differs, &run.old, &run.new);
            if same {
                found = Some((run.old, run.new));
            }
            Some(same)
        });
        found.map(|(old, new)| (smaller, old, new))
    }

    /// Look for a smaller input for the first groups. Groups that end at the same input were
    /// one and are joined.
    fn shrink(
        &self,
        groups: &mut Vec<Group>,
        inputs: &[ProgramInput],
        timeout: Duration,
        jobs: usize,
    ) {
        let deadline = Instant::now() + SHRINK_TIME;
        let count = groups.len().min(SHRUNK_GROUPS);
        for first in (0..count).step_by(jobs) {
            let last = (first + jobs).min(count);
            let found: Vec<_> = thread::scope(|scope| {
                let groups = &groups[..];
                let searches: Vec<_> = groups[first..last]
                    .iter()
                    .map(|group| {
                        // Trying a program that hangs again and again takes too long.
                        let hangs = matches!(group.new.end, End::TimedOut(_));
                        (group.stable != Some(false) && !hangs).then(|| {
                            scope.spawn(|| {
                                let start = &inputs[group.example];
                                self.smaller(groups, group, start, timeout, deadline)
                            })
                        })
                    })
                    .collect();
                searches
                    .into_iter()
                    .map(|search| search?.join().expect("no search panics"))
                    .collect()
            });
            for (group, found) in groups[first..last].iter_mut().zip(found) {
                if let Some((smaller, old, new)) = found {
                    (group.old, group.new) = (old, new);
                    group.smaller = Some(smaller);
                }
            }
        }
        let mut index = 0;
        while index < groups.len() {
            // Whatever is marked in them.
            let twin = groups[index].smaller.as_ref().and_then(|smaller| {
                groups[..index].iter().position(|group| {
                    let other = group.smaller.as_ref();
                    other.is_some_and(|other| other.runs_like(smaller))
                })
            });
            if let Some(twin) = twin {
                let joined = groups.remove(index);
                groups[twin].inputs.extend(joined.inputs);
                groups[twin].inputs.sort_unstable();
            } else {
                index += 1;
            }
        }
    }

    /// Run the old program again on the example of the first groups and mark those for which
    /// everything that differs is something else this time.
    fn repeat(&self, groups: &mut [Group], inputs: &[ProgramInput], timeout: Duration) {
        for group in groups.iter_mut().take(REPEATED_GROUPS) {
            let input = &inputs[group.example];
            let copies = &self.copies;
            let again =
                copies.lend(|copy| self.old.run(copies, copy, input, timeout, self.memory_mb));
            // A difference is real when one of the things that differ did not change by itself.
            let stable = again.is_ok_and(|again| {
                let changed = differing(&group.old, &again, self.ignore_stderr);
                group.differs.iter().any(|stream| !changed.contains(stream))
            });
            group.stable = Some(stable);
        }
    }
}

/// Default parallel job cap from CPU cores, system RAM, and the per-run memory limit.
fn default_jobs(cores: usize, total_memory_bytes: Option<u64>, memory_mb: u64) -> usize {
    let capped = cores.min(JOBS);
    let by_ram = memory_bytes_of_mb(memory_mb)
        .zip(total_memory_bytes)
        .map_or(capped, |(limit, total)| {
            usize::try_from(((total / 2) / limit).max(1)).unwrap_or(usize::MAX)
        });
    capped.min(by_ram).max(1)
}

/// How many copies make `count` runs of length `run` finish first, when each takes `effort` to
/// make: the smallest `jobs * effort + count * run / jobs`.
fn worthwhile(count: usize, run: Duration, effort: Duration) -> usize {
    let runs = run.as_secs_f64() * count as f64;
    let jobs = (runs / effort.as_secs_f64().max(1e-6)).sqrt();
    (jobs.round() as usize).max(1)
}

/// Collects what became of the inputs.
struct Collector {
    report: DiffReport,
    /// How many inputs the report has so far.
    count: usize,
    groups: Groups,
    old_worked: usize,
    old_failed: usize,
    new_worked: usize,
}

impl Collector {
    /// Run the inputs and add what became of them. Returns those that were compared or could not
    /// be checked.
    fn run<'a>(
        &mut self,
        programs: &Programs,
        inputs: &'a [ProgramInput],
        timeout: Duration,
        jobs: usize,
    ) -> Vec<&'a ProgramInput> {
        let mut kept = Vec::new();
        // In parts, so that not all outputs are held at once.
        for part in inputs.chunks(jobs * PART) {
            let outcomes = programs.compare_all(part, timeout, jobs);
            for (input, outcome) in part.iter().zip(outcomes) {
                if self.add(input, outcome) {
                    kept.push(input);
                }
            }
        }
        kept
    }

    /// Returns whether the input is part of the report.
    fn add(&mut self, input: &ProgramInput, outcome: Outcome) -> bool {
        let report = &mut self.report;
        let index = self.count;
        match outcome {
            Ok(Compared { differs, old, new }) => {
                if old.end == End::Code(0) {
                    self.old_worked += 1;
                } else {
                    self.old_failed += 1;
                }
                self.new_worked += usize::from(new.end == End::Code(0));
                report.tried.add(input);
                if let Some(count) = &mut report.stderr_ignored {
                    *count += usize::from(old.stderr != new.stderr);
                }
                if differs.is_empty() {
                    report.same += 1;
                } else {
                    self.groups.add(index, input, differs, old, new);
                }
            }
            // Nobody asked for this input, and there is nothing to compare the new program to.
            Err(Missing::Old(_)) if index >= report.given => {
                report.dropped += 1;
                return false;
            }
            Err(Missing::Old(reason) | Missing::New(reason)) => {
                report.not_checked.push((index, reason));
            }
        }
        self.count += 1;
        true
    }
}

/// Run both programs once per input, each run in its own copy of the project folder, and compare
/// what they did. When more inputs are asked for, do the same with inputs made from the given
/// ones, and look for a smaller input per group.
pub fn diff(request: DiffRequest) -> Result<DiffReport, ApiError> {
    if request.inputs.is_empty() {
        return Err(invalid("no inputs to compare"));
    }
    if request.memory_mb > MAX_MEMORY_MB {
        return Err(invalid(format!(
            "--memory-mb must be at most {MAX_MEMORY_MB}"
        )));
    }
    let directory = request
        .directory
        .canonicalize()
        .map_err(|err| invalid(format!("{}: {err}", request.directory.display())))?;
    let readers = request.readers.iter();
    let readers = readers
        .map(|reader| Reader::resolve(reader, &directory, request.timeout, request.memory_mb));
    let readers = readers.collect::<Result<_, _>>()?;
    let old = Program::resolve("old", &request.old, &directory)?;
    let new = Program::resolve("new", &request.new, &directory)?;
    let names = Names {
        old: old.names(&directory),
        new: new.names(&directory),
    };
    let mut programs = Programs {
        old,
        new,
        copies: Copies::new(&directory, &request.ignore_files, readers)?,
        ignore_stderr: request.ignore_stderr,
        memory_mb: request.memory_mb,
        names,
    };
    // Before anything else runs: without its inputs the answer would say too much.
    let asked = request.extra.unwrap_or(EXTRA);
    let mut generated = Vec::new();
    for line in request.generators.iter().filter(|_| asked > 0) {
        let generator = Program::resolve("generator", line, &directory)?;
        let inputs = generator.generate(
            line,
            &programs.copies,
            asked,
            request.timeout,
            request.memory_mb,
        )?;
        generated.extend(inputs);
    }
    let has_variable = request.inputs.iter().any(ProgramInput::has_variable_spot);
    let extra = request
        .extra
        .unwrap_or(if has_variable || !generated.is_empty() {
            EXTRA
        } else {
            0
        });
    let wanted_more = extra > 0 || !generated.is_empty();
    let mut outside = input::outside(&request.inputs, &directory);
    outside.extend(input::outside(&generated, &directory));
    outside.sort_unstable();
    outside.dedup();
    let options = programs.old.arguments.iter();
    let options = options.filter_map(|argument| input::option_name(argument));
    let given = request.inputs.len();
    let mut collector = Collector {
        report: DiffReport {
            given,
            stderr_ignored: request.ignore_stderr.then_some(0),
            wanted_more,
            never_changed: kept::never_changed(&request.inputs),
            marked: has_variable,
            outside,
            tried: Tried {
                options: options.map(str::to_owned).collect(),
                ..Tried::default()
            },
            ..DiffReport::default()
        },
        count: 0,
        groups: Groups::new(programs.names.clone()),
        old_worked: 0,
        old_failed: 0,
        new_worked: 0,
    };
    // One input alone shows how long a run takes, and so how many copies are worth their time.
    let (first, rest) = request.inputs.split_at(1);
    let start = Instant::now();
    collector.run(&programs, first, request.timeout, 1);
    let run = start.elapsed();
    let mut jobs = 1;
    if !rest.is_empty() {
        jobs = programs.provide(request.jobs, rest.len(), run);
        collector.run(&programs, rest, request.timeout, jobs);
    }
    let mut made: Vec<ProgramInput> = Vec::new();
    if !generated.is_empty() {
        jobs = programs.provide(request.jobs, generated.len(), run);
        let kept = collector.run(&programs, &generated, request.timeout, jobs);
        made.extend(kept.into_iter().cloned());
        collector.report.generated = made.len();
    }
    let mut left = extra;
    // Without a single result the commands are wrong, not the inputs.
    let mut unchanged = !wanted_more || programs.copies.changed_in_project().0.is_empty();
    if left > 0 && unchanged && collector.report.not_checked.len() < given {
        let mut maker = Maker::new(&request.inputs);
        collector.report.too_large = maker.too_large();
        jobs = programs.provide(request.jobs, left, run);
        while left > 0 && unchanged {
            let part: Vec<_> = maker.by_ref().take(left.min(jobs * PART)).collect();
            if part.is_empty() {
                break;
            }
            left -= part.len();
            let kept = collector.run(&programs, &part, request.timeout, jobs);
            made.extend(kept.into_iter().cloned());
            unchanged = programs.copies.changed_in_project().0.is_empty();
        }
    }
    let Collector {
        mut report,
        count: _,
        groups,
        old_worked,
        old_failed,
        new_worked,
    } = collector;
    report.inputs = request.inputs;
    report.inputs.append(&mut made);
    report.old_always_failed = old_failed > 0 && old_worked == 0;
    report.new_always_failed = old_worked > 0 && new_worked == 0;
    report.groups = groups.finish(given);
    // Before the first groups run again and shrink, so that these are the ones shown first.
    rare_last(&mut report);
    // More runs only when they were asked for.
    if wanted_more && unchanged {
        let (groups, inputs) = (&mut report.groups, &report.inputs);
        programs.repeat(groups, inputs, request.timeout);
        programs.shrink(groups, inputs, request.timeout, jobs);
    }
    (report.changed_in_project, report.ignored_in_project) = programs.copies.changed_in_project();
    report.unused_readers = programs.copies.unused_readers();
    report.observed_files = programs.copies.observed_files();
    // A smaller example may have lost its rare characters.
    rare_last(&mut report);
    Ok(report)
}

/// Move groups with characters that people rarely type to the end, unless one was given.
fn rare_last(report: &mut DiffReport) {
    let mut groups = mem::take(&mut report.groups);
    groups.sort_by_cached_key(|group| {
        group.inputs[0] >= report.given && !report.example(group).is_ascii()
    });
    report.groups = groups;
}

impl Program {
    /// The inputs that this program, given as `line`, prints when it is asked for `count`.
    fn generate(
        &self,
        line: &str,
        copies: &Copies,
        count: usize,
        timeout: Duration,
        memory_mb: u64,
    ) -> Result<Vec<ProgramInput>, ApiError> {
        let failed = |reason: String| {
            invalid(format!(
                "the generator {line} {reason}. Nothing was compared. Fix it, or run ata diff --extra 0 to go without it"
            ))
        };
        let asked = ProgramInput {
            args: vec![count.to_string()],
            env: BTreeMap::from([
                (SEED_ENV.to_owned(), "0".to_owned()),
                (COUNT_ENV.to_owned(), count.to_string()),
            ]),
            ..ProgramInput::default()
        };
        let output = copies.lend(|copy| self.run(copies, copy, &asked, timeout, memory_mb));
        let output = output.map_err(|err| failed(format!("gave no inputs: {err}")))?;
        let end = match output.end {
            End::Code(0) => None,
            End::Code(code) => Some(format!("ended with exit code {code}")),
            End::Signal(signal) => Some(format!("was ended by signal {signal}")),
            End::TimedOut(seconds) => Some(format!("did not finish within {seconds} s")),
            End::MemoryLimit(mb) => Some(format!("exceeded the memory limit ({mb} MiB)")),
        };
        if let Some(end) = end {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let error = match stderr.trim_end().lines().last() {
                Some(line) => format!(": {}", line.trim()),
                None => String::new(),
            };
            return Err(failed(format!("{end}{error}")));
        }
        let text = String::from_utf8(output.stdout)
            .map_err(|_| failed("printed something that is not UTF-8".into()))?;
        let non_empty: Vec<&str> = text
            .lines()
            .filter(|entry| !entry.trim().is_empty())
            .collect();
        if non_empty.len() > count {
            return Err(failed(format!(
                "printed {} inputs, more than the {count} it was asked for with its last argument",
                non_empty.len()
            )));
        }
        let joined = non_empty.join("\n");
        let parsed = crate::start::Inputs::new(Vec::new(), Some(&joined)).map_err(|err| {
            failed(format!(
                "printed something else than inputs: {}",
                err.message
            ))
        })?;
        let mut inputs = Vec::with_capacity(parsed.scenarios.len());
        for scenario in &parsed.scenarios {
            if let Some(plain) = parsed.plain.get(&scenario.scenario_id) {
                inputs.push(plain.clone());
            } else if let Some(cli) = ProgramInput::from_scenario(scenario) {
                inputs.push(cli);
            } else {
                return Err(failed(
                    "printed a scenario that is not one run of a program".into(),
                ));
            }
        }
        Ok(inputs)
    }

    /// Run the program on one input in `copy`, and see what it changed there. The error says why the run
    /// gave no result.
    fn run(
        &self,
        copies: &Copies,
        copy: &mut ProjectCopy,
        input: &ProgramInput,
        timeout: Duration,
        memory_mb: u64,
    ) -> Result<ProgramOutput, String> {
        copy.prepare(copies)?;
        let staged = copy.stage_files(copies, &input.files)?;
        let mut command = Command::new(copy.executable(copies, &self.executable));
        command
            .args(&self.arguments)
            .args(&input.args)
            // Some programs believe this more than the folder they run in.
            .env("PWD", &copy.folder)
            .envs(&input.env)
            .current_dir(&copy.folder);
        let side = self.side;
        let run = run_program(
            &mut command,
            input.stdin.clone(),
            timeout,
            MAX_CAPTURE,
            memory_bytes_of_mb(memory_mb),
        );
        let files = copy.changes_with(copies, side != "generator", staged.as_ref());
        let run = run.map_err(|err| format!("the {side} program could not run: {err}"))?;
        let (status, stdout, stderr) = match run {
            ProgramRun::Finished {
                status,
                stdout,
                stderr,
            } => (status, stdout, stderr),
            ProgramRun::TimedOut => {
                return Ok(ProgramOutput {
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    files: FileChanges::new(),
                    end: End::TimedOut(timeout.as_secs()),
                });
            }
            ProgramRun::MemoryLimit => {
                return Ok(ProgramOutput {
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    files: FileChanges::new(),
                    end: End::MemoryLimit(memory_mb),
                });
            }
        };
        let files = files.map_err(|err| {
            format!("the files the {side} program changed could not be read: {err}")
        })?;
        for (name, capture) in [("stdout", &stdout), ("stderr", &stderr)] {
            if capture.truncated {
                return Err(format!(
                    "the {side} program wrote more than {MAX_CAPTURE} bytes to {name}"
                ));
            }
        }
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;
        let Some(end) = exit_code(status).map(End::Code).or(signal.map(End::Signal)) else {
            return Err(format!("the {side} program ended without a status"));
        };
        Ok(ProgramOutput {
            stdout: copy.outward(copies, stdout.bytes),
            stderr: copy.outward(copies, stderr.bytes),
            files,
            end,
        })
    }
}

/// Refuse a generator that could not start.
pub(crate) fn check_generator(line: &str, directory: &Path) -> Result<(), ApiError> {
    Program::resolve("generator", line, directory).map(drop)
}

pub(crate) fn invalid(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `rustc` and `cargo` are on `PATH` wherever these tests run, on every platform.
    fn request(old: &str, new: &str, args: &[&str]) -> DiffRequest {
        DiffRequest {
            old: old.into(),
            new: new.into(),
            directory: "src".into(),
            inputs: vec![ProgramInput {
                args: args.iter().map(|&arg| arg.to_owned()).collect(),
                ..ProgramInput::default()
            }],
            timeout: Duration::from_secs(60),
            memory_mb: ata_host::DEFAULT_MEMORY_MB,
            generators: Vec::new(),
            extra: Some(0),
            ignore_stderr: false,
            jobs: None,
            ignore_files: Vec::new(),
            readers: Vec::new(),
        }
    }

    #[test]
    fn two_programs_are_run_and_compared() {
        let same = diff(request("rustc", "rustc", &["--version"])).unwrap();
        assert_eq!((same.same, same.verdict()), (1, Verdict::NoDifference));
        assert!(!same.old_always_failed);

        let different = diff(request("rustc", "cargo", &["--version"])).unwrap();
        assert_eq!(different.verdict(), Verdict::Difference);
        assert_eq!(different.groups[0].differs, [Stream::Stdout]);
        assert_eq!(different.different(), 1);

        let failed = diff(request("rustc", "rustc", &["--no-such-option"])).unwrap();
        assert_eq!(failed.verdict(), Verdict::NoDifference);
        assert!(failed.old_always_failed);
    }

    #[test]
    fn default_jobs_caps_by_ram_and_cores() {
        const GIB: u64 = 1 << 30;
        assert_eq!(default_jobs(8, Some(8 * GIB), 1024), 4);
        assert_eq!(default_jobs(8, Some(8 * GIB), 2048), 2);
        assert_eq!(default_jobs(16, Some(64 * GIB), 1024), 8);
        assert_eq!(default_jobs(16, Some(64 * GIB), 8192), 4);
        assert_eq!(default_jobs(16, Some(8 * GIB), 0), 8);
        assert_eq!(default_jobs(4, Some(8 * GIB), 0), 4);
        assert_eq!(default_jobs(8, None, 1024), 8);
        assert_eq!(default_jobs(8, Some(GIB), 4096), 1);
    }

    #[test]
    fn copies_are_made_only_when_they_save_time() {
        let jobs = |count, run, effort| {
            worthwhile(
                count,
                Duration::from_millis(run),
                Duration::from_millis(effort),
            )
        };
        assert_eq!(jobs(20, 200, 1000), 2);
        assert_eq!(jobs(2, 10, 1000), 1);
        assert!(jobs(200, 50, 5) > 8);
        assert!(jobs(1, 1, 0) > 8);
    }

    #[test]
    fn nothing_to_compare_is_an_error() {
        let mut empty = request("rustc", "rustc", &[]);
        empty.inputs.clear();
        assert_eq!(diff(empty).unwrap_err().message, "no inputs to compare");
        let missing = diff(request("rustc", "no-such-program-here", &[])).unwrap_err();
        assert!(
            missing.message.starts_with("new program: "),
            "{}",
            missing.message
        );
        let mut too_high = request("rustc", "rustc", &["--version"]);
        too_high.memory_mb = MAX_MEMORY_MB + 1;
        assert!(
            diff(too_high)
                .unwrap_err()
                .message
                .contains("--memory-mb must be at most")
        );
    }

    #[test]
    fn an_input_that_cannot_start_does_not_lose_the_others() {
        let mut request = request("rustc", "cargo", &["--version"]);
        request.inputs.push(ProgramInput {
            args: vec!["x".repeat(4 << 20)],
            ..ProgramInput::default()
        });
        let report = diff(request).unwrap();
        assert_eq!(report.different(), 1);
        assert_eq!(report.not_checked.len(), 1);
        let reason = &report.not_checked[0].1;
        assert!(
            reason.starts_with("the old program could not run: "),
            "{reason}"
        );
    }

    #[test]
    fn what_was_tried_names_options_and_variables() {
        let mut tried = Tried::default();
        assert_eq!(
            tried.to_string(),
            "no arguments and nothing on stdin. Options: none. Variables: none."
        );
        tried.add(&ProgramInput {
            args: ["--tax=8", "-5", "--sort", "name", "-"]
                .map(str::to_owned)
                .into(),
            stdin: b"x".to_vec(),
            env: [("LANG".to_owned(), String::new())].into(),
            ..ProgramInput::default()
        });
        assert_eq!(
            tried.to_string(),
            "stdin, arguments. Options: --sort, --tax. Variables: LANG."
        );
    }

    #[test]
    fn an_unchecked_input_is_never_a_match() {
        let report = |groups, not_checked| DiffReport {
            same: 5,
            groups,
            not_checked,
            ..DiffReport::default()
        };
        let unchecked = || vec![(0, "slow".to_owned())];
        assert_eq!(
            report(Vec::new(), unchecked()).verdict(),
            Verdict::NotChecked
        );
        let mut skipped = report(Vec::new(), Vec::new());
        assert_eq!(skipped.verdict(), Verdict::NoDifference);
        skipped.skipped = 1;
        assert_eq!(skipped.verdict(), Verdict::NotChecked);
        let output = |stdout: &str| ProgramOutput {
            stdout: stdout.into(),
            stderr: Vec::new(),
            files: FileChanges::new(),
            end: End::Code(0),
        };
        let mut groups = Groups::default();
        groups.add(
            1,
            &ProgramInput::default(),
            vec![Stream::Stdout],
            output("a"),
            output("b"),
        );
        assert_eq!(
            report(groups.finish(2), unchecked()).verdict(),
            Verdict::Difference
        );
    }
}
