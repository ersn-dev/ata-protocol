//! `ata diff OLD NEW`: run two programs on the same inputs and group where they differ. Needs no
//! session and writes no state; the result helps while writing and is never gate evidence.
//!
//! - `input`: the two command lines and the inputs, from a folder of samples or JSON lines.
//! - `group`: where two outputs first differ, and which differences look alike.
//! - `multiply`: new inputs made from the given ones. `shrink`: a smaller input per group.
//! - `kept`: what in the given inputs never changed.

mod group;
mod input;
mod kept;
mod multiply;
mod shrink;

pub use group::{Group, LineDifference, Stream, first_difference, is_hidden};
pub(crate) use input::text_or_bytes;
pub use input::{ProgramInput, read_inputs, read_samples};

use std::{
    collections::BTreeSet,
    fmt, fs, mem,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use ata_host::{ProgramRun, exit_code, run_program};
use ata_types::api::{ApiError, ErrorCode};

use group::{Groups, differing};
use input::Program;
use multiply::Maker;

/// Bound on each captured stream; an input whose output exceeds it is not compared.
const MAX_CAPTURE: usize = 4 << 20;
/// For how many groups a smaller input is searched, how many inputs are tried for each, and
/// how long all of it may take.
const SHRUNK_GROUPS: usize = 5;
const SHRINK_TRIES: usize = 60;
const SHRINK_TIME: Duration = Duration::from_secs(20);

/// How many inputs run at once when the request names no number.
const JOBS: usize = 8;
/// How many inputs per job are compared before the next ones are made.
const PART: usize = 4;
/// How many given inputs run alone first, to see whether the programs change files.
const ALONE: usize = 3;
/// How many files in the folder are watched for changes; with more, none are.
const WATCHED: usize = 20_000;
/// Folders that are not watched: Git's, installed packages and Python's compiled files.
const IGNORED: [&str; 4] = [".git", ".venv", "node_modules", "__pycache__"];
/// For how many groups the old program runs again, to see whether its output is stable.
const REPEATED_GROUPS: usize = 10;

/// Two programs to run on the same inputs.
#[derive(Debug)]
pub struct DiffRequest {
    /// Command line of the program that defines the behavior.
    pub old: String,
    /// Command line of the program that must behave the same.
    pub new: String,
    /// The folder both programs run in.
    pub directory: PathBuf,
    /// What each program is given, one run per input and side.
    pub inputs: Vec<ProgramInput>,
    /// Bound on each run.
    pub timeout: Duration,
    /// How many inputs to make from the given ones. With 0 only the given inputs run, once per
    /// program: nothing is repeated or made smaller.
    pub extra: usize,
    /// Whether a difference in stderr alone counts as the same.
    pub ignore_stderr: bool,
    /// How many inputs run at once; `None` for as many as the machine has cores, at most 8.
    pub jobs: Option<usize>,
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
}

/// What one run of a program did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramOutput {
    /// Bytes written to stdout.
    pub stdout: Vec<u8>,
    /// Bytes written to stderr.
    pub stderr: Vec<u8>,
    /// How it ended.
    pub end: End,
}

/// The comparison of two programs. Every input is the same, different or not checked.
#[derive(Debug)]
pub struct DiffReport {
    /// The inputs, in the order they ran: the given ones, then the ones made from them.
    pub inputs: Vec<ProgramInput>,
    /// How many of the inputs were given.
    pub given: usize,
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
    /// Whether the programs changed files in their folder.
    pub changed_files: Option<ChangedFiles>,
    /// Whether changes of files could be seen at all.
    pub watched: bool,
    /// How many given inputs were too large to make others from.
    pub too_large: usize,
    /// On how many inputs stderr differed, when that was not counted.
    pub stderr_ignored: Option<usize>,
    /// How many made inputs were dropped because the old program gave no result.
    pub dropped: usize,
    /// How many made inputs did not run, because others changed files.
    pub not_run: usize,
    /// Whether inputs were to be made from the given ones.
    pub wanted_more: bool,
    /// Indexes of given inputs that hold a value or a stdin ATA may not change. Of inputs that
    /// differ only in what ATA may change, the first.
    pub never_changed: Vec<usize>,
    /// Whether ATA may change something in a given input.
    pub marked: bool,
    /// What the compared inputs used.
    pub tried: Tried,
}

/// When it was seen that the programs change files in their folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedFiles {
    /// Before several inputs ran at once.
    Early,
    /// Only after several inputs had run at once.
    AtOnce,
    /// Only after inputs had run that ATA made. It then stopped.
    Changed,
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
    fn add(&mut self, input: &ProgramInput) {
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
    /// No input differs, but at least one was not checked.
    NotChecked,
}

impl DiffReport {
    /// How many inputs differ.
    pub fn different(&self) -> usize {
        self.groups.iter().map(|group| group.inputs.len()).sum()
    }

    /// The overall result. An unchecked input never counts as a match.
    pub fn verdict(&self) -> Verdict {
        if !self.groups.is_empty() {
            Verdict::Difference
        } else if !self.not_checked.is_empty() {
            Verdict::NotChecked
        } else {
            Verdict::NoDifference
        }
    }

    /// Whether nothing differs only because both programs failed on every input.
    pub fn both_always_failed(&self) -> bool {
        self.old_always_failed && self.verdict() == Verdict::NoDifference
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
        let mut notes = vec![
            "Only these inputs were compared. Files the programs write were not, and each program can see the files the other left.".to_owned(),
        ];
        let mut note = |text: &str| notes.push(text.to_owned());
        if let Some(count) = self.stderr_ignored.filter(|&count| count > 0) {
            note(&format!(
                "stderr differed on {count} of the inputs and was not counted."
            ));
        }
        if self.dropped > 0 {
            note(&format!(
                "{} made inputs were dropped, because the old program gave no result for them.",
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
        match self.changed_files {
            Some(ChangedFiles::Early) => {
                note("The programs change files in this folder, so the inputs ran one at a time.")
            }
            Some(ChangedFiles::AtOnce) => note(
                "The programs change files in this folder. ATA saw this only after several inputs had run at once. If they use the same files, repeat this with --jobs 1.",
            ),
            Some(ChangedFiles::Changed) => {
                let not_run = match self.not_run {
                    0 => String::new(),
                    count => format!(" {count} more inputs were not run."),
                };
                note(&format!(
                    "Inputs that ATA made changed files in this folder, and no given input did. ATA stopped there.{not_run} Check whether what is marked can do harm."
                ));
            }
            None => {}
        }
        if !self.watched {
            note(
                "There are too many files in this folder to see whether the programs change them.",
            );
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
        if !self.groups.is_empty() {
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
        notes
    }

    /// What to do next.
    pub fn next(&self) -> String {
        match self.verdict() {
            Verdict::NoDifference if self.old_always_failed => {
                "check the commands and the inputs, or add an input that works"
            }
            Verdict::NoDifference if !self.marked && !self.never_changed.is_empty() => {
                return format!(
                    "mark what can do no harm whatever stands there, as in {MARK}, and run it again with --extra 300 to try other values, or continue with the next part"
                );
            }
            Verdict::NoDifference if self.changed_files == Some(ChangedFiles::Changed) => {
                "check which files the made inputs changed before you run this again"
            }
            Verdict::NoDifference if !self.wanted_more => {
                "run it again with --extra 300 to try more inputs made from these, or continue with the next part"
            }
            Verdict::NoDifference => "add other inputs, or continue with the next part",
            Verdict::Difference
                if self.groups.iter().any(|group| group.stable == Some(false))
                    && self.groups.iter().all(|group| group.stable != Some(true)) =>
            {
                "make the old program give the same output every time, for example with a fixed date or seed"
            }
            Verdict::Difference => "fix the new program, then run the same command again",
            Verdict::NotChecked => {
                "change what kept these inputs from being checked, then run the same command again"
            }
        }
        .to_owned()
    }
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
    ignore_stderr: bool,
}

impl Programs {
    /// Run both programs on one input, the old one first.
    fn compare(&self, input: &ProgramInput, timeout: Duration) -> Outcome {
        let old = self.old.run(input, timeout).map_err(Missing::Old)?;
        if let End::TimedOut(seconds) = old.end {
            return Err(Missing::Old(format!(
                "the old program did not finish within {seconds} s"
            )));
        }
        let new = self.new.run(input, timeout).map_err(Missing::New)?;
        Ok(Compared {
            differs: differing(&old, &new, self.ignore_stderr),
            old,
            new,
        })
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

    /// A smaller input for one of the groups and what the programs do with it. Stops when `watch`
    /// sees a change.
    fn smaller(
        &self,
        groups: &[Group],
        group: &Group,
        start: &ProgramInput,
        timeout: Duration,
        deadline: Instant,
        watch: Option<&Watch>,
    ) -> Option<(ProgramInput, ProgramOutput, ProgramOutput)> {
        let mut found = None;
        let smaller = shrink::shrink(start.clone(), SHRINK_TRIES, |input| {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let run = self.compare(input, timeout.min(left));
            if watch.is_some_and(Watch::sees_change) {
                return None;
            }
            let Ok(run) = run else {
                return Some(false);
            };
            let same = group.holds(groups, &run.differs, &run.old, &run.new);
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
        watch: Option<&Watch>,
    ) {
        let deadline = Instant::now() + SHRINK_TIME;
        let count = groups.len().min(SHRUNK_GROUPS);
        for first in (0..count).step_by(jobs) {
            if watch.is_some_and(Watch::sees_change) {
                break;
            }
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
                                self.smaller(groups, group, start, timeout, deadline, watch)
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
            let again = self.old.run(&inputs[group.example], timeout);
            // A difference is real when one of the things that differ did not change by itself.
            let stable = again.is_ok_and(|again| {
                let changed = differing(&group.old, &again, self.ignore_stderr);
                group.differs.iter().any(|stream| !changed.contains(stream))
            });
            group.stable = Some(stable);
        }
    }
}

/// The files in the project folder before the programs ran.
struct Watch<'a> {
    directory: &'a Path,
    before: Option<Files>,
}

/// Name, size and time of the files in a folder and its subfolders.
type Files = BTreeSet<(PathBuf, u64, Option<SystemTime>)>;

impl<'a> Watch<'a> {
    fn new(directory: &'a Path) -> Self {
        Self {
            directory,
            before: files_in(directory),
        }
    }

    /// Whether a file was added, changed or removed since then.
    fn sees_change(&self) -> bool {
        self.before.is_some() && files_in(self.directory) != self.before
    }
}

/// The files in a folder, without what tools keep there for themselves. `None` when there are
/// too many.
fn files_in(directory: &Path) -> Option<Files> {
    let mut files = BTreeSet::new();
    let mut folders = vec![directory.to_owned()];
    while let Some(folder) = folders.pop() {
        // What cannot be read cannot be watched, but the rest can.
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if IGNORED.iter().any(|ignored| name == *ignored) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                folders.push(entry.path());
            } else {
                files.insert((entry.path(), metadata.len(), metadata.modified().ok()));
            }
            if files.len() + folders.len() > WATCHED {
                return None;
            }
        }
    }
    Some(files)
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
                    self.groups.add(index, input.size(), differs, old, new);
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

/// Run both programs once per input, the old one first, and compare what they did. When more
/// inputs are asked for, do the same with inputs made from the given ones, and look for a
/// smaller input per group.
pub fn diff(request: DiffRequest) -> Result<DiffReport, ApiError> {
    if request.inputs.is_empty() {
        return Err(invalid("no inputs to compare"));
    }
    let directory = request
        .directory
        .canonicalize()
        .map_err(|err| invalid(format!("{}: {err}", request.directory.display())))?;
    let programs = Programs {
        old: Program::resolve("old", &request.old, &directory)?,
        new: Program::resolve("new", &request.new, &directory)?,
        ignore_stderr: request.ignore_stderr,
    };
    let options = programs.old.arguments.iter();
    let options = options.filter_map(|argument| input::option_name(argument));
    let given = request.inputs.len();
    let mut collector = Collector {
        report: DiffReport {
            inputs: Vec::new(),
            given,
            same: 0,
            groups: Vec::new(),
            not_checked: Vec::new(),
            old_always_failed: false,
            new_always_failed: false,
            changed_files: None,
            watched: true,
            too_large: 0,
            stderr_ignored: request.ignore_stderr.then_some(0),
            dropped: 0,
            not_run: 0,
            wanted_more: request.extra > 0,
            never_changed: kept::never_changed(&request.inputs),
            marked: request
                .inputs
                .iter()
                .any(|input| input.vary_stdin || !input.vary.is_empty()),
            tried: Tried {
                options: options.map(str::to_owned).collect(),
                ..Tried::default()
            },
        },
        count: 0,
        groups: Groups::default(),
        old_worked: 0,
        old_failed: 0,
        new_worked: 0,
    };
    let mut jobs = request.jobs.unwrap_or_else(|| {
        thread::available_parallelism().map_or(1, |cores| cores.get().min(JOBS))
    });
    let watch = Watch::new(&directory);
    collector.report.watched = watch.before.is_some();
    let (first, rest) = request.inputs.split_at(ALONE.min(given));
    collector.run(&programs, first, request.timeout, 1);
    let mut changed_files = watch.sees_change().then_some(ChangedFiles::Early);
    if changed_files.is_some() {
        jobs = 1;
    }
    collector.run(&programs, rest, request.timeout, jobs);
    if changed_files.is_none() && watch.sees_change() {
        let seen_in_time = jobs == 1;
        changed_files = Some(if seen_in_time {
            ChangedFiles::Early
        } else {
            ChangedFiles::AtOnce
        });
        jobs = 1;
    }
    let mut made: Vec<ProgramInput> = Vec::new();
    let mut left = request.extra;
    // Without a single result the commands are wrong, not the inputs.
    if left > 0 && collector.report.not_checked.len() < given {
        let mut maker = Maker::new(&request.inputs);
        collector.report.too_large = maker.too_large();
        while left > 0 {
            let part: Vec<_> = maker.by_ref().take(left.min(jobs * PART)).collect();
            if part.is_empty() {
                break;
            }
            left -= part.len();
            let kept = collector.run(&programs, &part, request.timeout, jobs);
            made.extend(kept.into_iter().cloned());
            // No given input did this, so what is marked may do more harm than was thought.
            if changed_files.is_none() && watch.sees_change() {
                changed_files = Some(ChangedFiles::Changed);
                collector.report.not_run = left;
                break;
            }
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
    // More runs only when they were asked for, and not after made inputs changed files.
    if changed_files != Some(ChangedFiles::Changed) && request.extra > 0 {
        let watch = changed_files.is_none().then_some(&watch);
        let (groups, inputs) = (&mut report.groups, &report.inputs);
        programs.repeat(groups, inputs, request.timeout);
        programs.shrink(groups, inputs, request.timeout, jobs, watch);
        if watch.is_some_and(Watch::sees_change) {
            changed_files = Some(ChangedFiles::Changed);
        }
    }
    report.changed_files = changed_files;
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
    /// Run the program on one input. The error says why the run gave no result.
    fn run(&self, input: &ProgramInput, timeout: Duration) -> Result<ProgramOutput, String> {
        let mut command = Command::new(&self.executable);
        command
            .args(&self.arguments)
            .args(&input.args)
            .envs(&input.env)
            .current_dir(&self.directory);
        let side = self.side;
        let run = run_program(&mut command, input.stdin.clone(), timeout, MAX_CAPTURE)
            .map_err(|err| format!("the {side} program could not run: {err}"))?;
        let ProgramRun::Finished {
            status,
            stdout,
            stderr,
        } = run
        else {
            return Ok(ProgramOutput {
                stdout: Vec::new(),
                stderr: Vec::new(),
                end: End::TimedOut(timeout.as_secs()),
            });
        };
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
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            end,
        })
    }
}

fn invalid(message: impl Into<String>) -> ApiError {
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
            directory: ".".into(),
            inputs: vec![ProgramInput {
                args: args.iter().map(|&arg| arg.to_owned()).collect(),
                ..ProgramInput::default()
            }],
            timeout: Duration::from_secs(60),
            extra: 0,
            ignore_stderr: false,
            jobs: None,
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
            inputs: Vec::new(),
            given: 0,
            same: 5,
            groups,
            not_checked,
            old_always_failed: false,
            new_always_failed: false,
            changed_files: None,
            watched: true,
            too_large: 0,
            stderr_ignored: None,
            dropped: 0,
            not_run: 0,
            wanted_more: false,
            never_changed: Vec::new(),
            marked: false,
            tried: Tried::default(),
        };
        let unchecked = || vec![(0, "slow".to_owned())];
        assert_eq!(
            report(Vec::new(), unchecked()).verdict(),
            Verdict::NotChecked
        );
        let output = |stdout: &str| ProgramOutput {
            stdout: stdout.into(),
            stderr: Vec::new(),
            end: End::Code(0),
        };
        let mut groups = Groups::default();
        groups.add(1, 1, vec![Stream::Stdout], output("a"), output("b"));
        assert_eq!(
            report(groups.finish(2), unchecked()).verdict(),
            Verdict::Difference
        );
    }
}
