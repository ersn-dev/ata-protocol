//! `ata diff`: reads the options and inputs and prints the comparison for a person or an agent.
//! The comparison itself is `ata_runtime::diff`.

use std::{
    fs,
    io::{self, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
    time::Duration,
};

use ata_host::MAX_MEMORY_MB;
use ata_runtime::{
    RuntimeConfig,
    diff::{
        self, DiffReport, DiffRequest, End, Group, LineDifference, ProgramInput, RecordingDiff,
        SessionDiffRequest, Stream, file_status, first_difference, first_file_difference,
        is_hidden, read_inputs, read_samples,
    },
    final_report::{DifferenceCause, format_inline_value},
    start::{DEFAULT_MEMORY_MB, DEFAULT_TIMEOUT_SECONDS},
};
use ata_types::{api::ApiError, json::serde_json::Value as Json, scenario::Scenario, value::Value};

use crate::{
    invalid_request,
    output::{canonical, printable},
};

/// How many groups and unchecked inputs are printed; `--json` holds all of them.
const SHOWN: usize = 10;
/// How much of an input is printed on its line.
const INPUT_WIDTH: usize = 200;
/// How many changed files are named for each program.
const FILES: usize = 6;

#[derive(clap::Args)]
pub(crate) struct Diff {
    /// Part of the migration in this folder. With NEW, the command of the program that defines the
    /// behavior.
    #[arg(value_name = "PART|OLD")]
    first: Option<String>,
    /// Command of the program that must behave the same.
    #[arg(value_name = "NEW")]
    new: Option<String>,
    /// Folder whose files are given on stdin, one input each. Only with OLD and NEW.
    #[arg(long, value_name = "DIR")]
    samples: Option<PathBuf>,
    /// File with one JSON input per line, or `-` for stdin. Only with OLD and NEW.
    #[arg(long, value_name = "FILE")]
    inputs: Option<PathBuf>,
    /// Time limit for each run, in seconds [default: 10, or what ata start was given]
    #[arg(long, value_name = "N")]
    timeout_seconds: Option<NonZeroU32>,
    /// Resident memory limit per process tree, in MiB; 0 disables the limit [default: 1024, or
    /// what ata start was given]
    #[arg(long, value_name = "N",
        value_parser = clap::value_parser!(u64).range(0..=MAX_MEMORY_MB))]
    memory_mb: Option<u64>,
    /// Also run N inputs made from the given ones, and make the examples smaller [default: 100 when
    /// inputs have variable values, otherwise 0]
    #[arg(long, value_name = "N")]
    extra: Option<usize>,
    /// Do not count differences in stderr; the answer says how many there were.
    #[arg(long)]
    ignore_stderr: bool,
    /// Do not count changes of this file or folder in the project folder. Can be repeated.
    #[arg(long, value_name = "PATH")]
    ignore_file: Vec<PathBuf>,
    /// Compare what a command shows of a file instead of its bytes. Can be repeated.
    #[arg(long, value_name = "FILE=COMMAND")]
    read_with: Vec<String>,
    /// How many inputs run at once [default: the number of cores, capped by half of host RAM, at most 8]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=64))]
    jobs: Option<u8>,
}

impl Diff {
    /// Compare the two given programs, or those of the migration in `project`.
    pub(crate) fn run(
        self,
        project: PathBuf,
        config: RuntimeConfig,
    ) -> Result<DiffReport, ApiError> {
        let has_inputs = self.samples.is_some() || self.inputs.is_some();
        let timeout = self.timeout_seconds.map(NonZeroU32::get);
        let seconds = |seconds: u32| Duration::from_secs(seconds.into());
        let jobs = self.jobs.map(usize::from);
        match (self.first, self.new) {
            (Some(_), Some(_)) if !has_inputs => Err(invalid_request(
                "say what to run the two programs on: --inputs FILE or --samples DIR",
            )),
            (Some(old), Some(new)) => diff::diff(DiffRequest {
                old,
                new,
                directory: project,
                inputs: read(self.samples, self.inputs)?,
                timeout: seconds(timeout.unwrap_or(DEFAULT_TIMEOUT_SECONDS)),
                memory_mb: self.memory_mb.unwrap_or(DEFAULT_MEMORY_MB),
                generators: Vec::new(),
                extra: self.extra,
                ignore_stderr: self.ignore_stderr,
                jobs,
                ignore_files: self.ignore_file,
                readers: self.read_with,
            }),
            _ if has_inputs => Err(invalid_request(
                "--inputs and --samples need both programs: ata diff OLD NEW --inputs FILE. Without them ata diff uses the recorded inputs; to record more: ata add FILE",
            )),
            (part, _) => diff::diff_session(
                project,
                SessionDiffRequest {
                    part,
                    timeout: timeout.map(seconds),
                    memory_mb: self.memory_mb,
                    extra: self.extra,
                    ignore_stderr: self.ignore_stderr,
                    jobs,
                    ignore_files: self.ignore_file,
                    readers: self.read_with,
                },
                config,
            ),
        }
    }
}

/// The inputs named on the command line: samples first, then the JSON lines.
fn read(samples: Option<PathBuf>, inputs: Option<PathBuf>) -> Result<Vec<ProgramInput>, ApiError> {
    let mut all = match samples {
        Some(directory) => read_samples(&directory)?,
        None => Vec::new(),
    };
    if let Some(path) = inputs {
        all.extend(read_inputs(&read_text(&path)?)?);
    }
    Ok(all)
}

/// The text of a file, or of stdin for `-`.
pub(crate) fn read_text(path: &Path) -> Result<String, ApiError> {
    if path.as_os_str() == "-" {
        io::read_to_string(io::stdin())
    } else {
        fs::read_to_string(path)
    }
    .map_err(|err| invalid_request(&format!("inputs {}: {err}", path.display())))
}

/// Print what was compared, one example per group of differences, and the next step.
pub(crate) fn show(out: &mut impl Write, report: &DiffReport) -> io::Result<()> {
    if let Some(recording) = &report.recording {
        return show_recording(out, report, recording);
    }
    let made = report.inputs.len() - report.given - report.generated;
    let mut parts = vec![format!("{} the same", report.same)];
    if report.both_always_failed() {
        parts.push("but both programs failed every time".to_owned());
    }
    if report.different() > 0 {
        parts.push(format!("{} different", report.different()));
    }
    if !report.not_checked.is_empty() {
        parts.push(format!("{} not checked", report.not_checked.len()));
    }
    let noun = if report.given == 1 { "input" } else { "inputs" };
    let recorded = if report.part.is_some() {
        "recorded "
    } else {
        ""
    };
    let mut ran = vec![format!("{} {recorded}{noun}", report.given)];
    if made > 0 {
        let from = if report.given == 1 { "it" } else { "them" };
        ran.push(format!("{made} made from {from}"));
    }
    if report.generated > 0 {
        ran.push(format!("{} from the generator", report.generated));
    }
    let last = ran.pop().unwrap_or_default();
    let ran = match ran.is_empty() {
        true => last,
        false => format!("{} and {last}", ran.join(", ")),
    };
    writeln!(out, "Compared {ran}: {}", parts.join(", "))?;
    writeln!(out, "Tried: {}", report.tried)?;
    for (number, group) in report.groups.iter().take(SHOWN).enumerate() {
        writeln!(out)?;
        show_group(out, number + 1, group, report)?;
    }
    more(out, report.groups.len(), "groups of differences")?;
    if !report.not_checked.is_empty() {
        writeln!(out, "\nNot checked:")?;
        for (index, reason) in report.not_checked.iter().take(SHOWN) {
            writeln!(out, "  {reason}: {}", describe(&report.inputs[*index]))?;
        }
        more(out, report.not_checked.len(), "inputs")?;
    }
    writeln!(out)?;
    for note in report.notes() {
        writeln!(out, "Note: {note}")?;
    }
    writeln!(out, "Next: {}", report.next())?;
    Ok(())
}

/// The comparison with a recording: one example per group with the steps of its input.
fn show_recording(
    out: &mut impl Write,
    report: &DiffReport,
    recording: &RecordingDiff,
) -> io::Result<()> {
    let noun = if report.given == 1 { "input" } else { "inputs" };
    let mut parts = vec![format!("{} the same", report.same)];
    if recording.different > 0 {
        parts.push(format!("{} different", recording.different));
    }
    if !report.not_checked.is_empty() {
        parts.push(format!("{} not checked", report.not_checked.len()));
    }
    writeln!(
        out,
        "Compared the new program with the recording on {} {noun}: {}",
        report.given,
        parts.join(", ")
    )?;
    for (number, group) in recording.groups.iter().take(SHOWN).enumerate() {
        let count = group.inputs.len();
        let (noun, verb) = if count == 1 {
            ("input", "differs")
        } else {
            ("inputs", "differ")
        };
        let what = match &group.difference.cause {
            DifferenceCause::Mismatch { location, kind } => format!("{location}: {kind}"),
            DifferenceCause::CrashStderr => "stderr of runs that both failed".to_owned(),
            DifferenceCause::WaitingDecision { proposal, location } => {
                format!("{location}: waits for the decision on {proposal}")
            }
            DifferenceCause::Incomplete { reason } => reason.clone(),
        };
        writeln!(
            out,
            "\n{}. {count} {noun} {verb} in {}",
            number + 1,
            printable(&what)
        )?;
        show_scenario(out, &recording.inputs[group.inputs[0]])?;
        if let Some(example) = &group.difference.example {
            writeln!(out, "  at {}:", printable(&example.path))?;
            for (side, value) in [("old", &example.expected), ("new", &example.actual)] {
                let text = value
                    .as_ref()
                    .map_or("(nothing)", |value| value.text.as_str());
                writeln!(out, "    {side}: {}", printable(text))?;
            }
        }
    }
    more(out, recording.groups.len(), "groups of differences")?;
    if !report.not_checked.is_empty() {
        writeln!(out, "\nNot checked:")?;
        for (index, reason) in report.not_checked.iter().take(SHOWN) {
            writeln!(out, "  {}", printable(reason))?;
            show_scenario(out, &recording.inputs[*index])?;
        }
        more(out, report.not_checked.len(), "inputs")?;
    }
    writeln!(out)?;
    for note in report.notes() {
        writeln!(out, "Note: {}", printable(&note))?;
    }
    writeln!(out, "Next: {}", report.next())
}

/// The steps of a recorded input, one per line.
fn show_scenario(out: &mut impl Write, scenario: &Scenario) -> io::Result<()> {
    writeln!(out, "  input {}:", scenario.scenario_id)?;
    let steps = scenario.body["steps"].as_array();
    for (number, step) in steps.into_iter().flatten().enumerate() {
        let action = step["action"].as_str().unwrap_or_default();
        let input = match step.get("input").map(Value::from_json) {
            Some(Ok(value)) => format_inline_value(&value),
            _ => String::new(),
        };
        writeln!(
            out,
            "    {}. {} {}",
            number + 1,
            printable(action),
            printable(&input)
        )?;
    }
    Ok(())
}

fn more(out: &mut impl Write, count: usize, what: &str) -> io::Result<()> {
    if count > SHOWN {
        writeln!(out, "\n{} more {what}; see --json", count - SHOWN)?;
    }
    Ok(())
}

fn show_group(
    out: &mut impl Write,
    number: usize,
    group: &Group,
    report: &DiffReport,
) -> io::Result<()> {
    let differs: Vec<_> = group.differs.iter().map(|stream| stream.as_str()).collect();
    let count = group.inputs.len();
    let (noun, verb) = if count == 1 {
        ("input", "differs")
    } else {
        ("inputs", "differ")
    };
    writeln!(
        out,
        "{number}. {count} {noun} {verb} in {}",
        differs.join(", ")
    )?;
    let source = match group.smaller.is_none() && report.is_generated(group.example) {
        true => " (from the generator)",
        false => "",
    };
    writeln!(
        out,
        "  smallest input: {}{source}",
        describe(report.example(group))
    )?;
    if group.stable == Some(false) {
        writeln!(
            out,
            "  not stable: the old program gave another output for it the second time"
        )?;
    }
    let given = group.inputs[0];
    if given < report.given && (group.smaller.is_some() || group.example >= report.given) {
        writeln!(out, "  seen with: {}", describe(&report.inputs[given]))?;
    }
    // How a program explains its failure helps even when stderr is not counted.
    let explains = report.stderr_ignored.is_some() && group.differs.contains(&Stream::Exit);
    let shown = group.differs.iter().map(|stream| (stream, ""));
    for (stream, mark) in shown.chain(explains.then_some((&Stream::Stderr, " (not counted)"))) {
        let (old, new) = match stream {
            Stream::Exit => {
                writeln!(
                    out,
                    "  exit code: old {}, new {}",
                    end(group.old.end),
                    end(group.new.end)
                )?;
                continue;
            }
            Stream::Stdout => (&group.old.stdout, &group.new.stdout),
            Stream::Stderr => (&group.old.stderr, &group.new.stderr),
            Stream::Files => {
                show_files(out, group)?;
                continue;
            }
        };
        let Some(found) = first_difference(old, new) else {
            continue;
        };
        writeln!(out, "  {}{mark}, line {}:", stream.as_str(), found.line)?;
        show_lines(out, found)?;
    }
    Ok(())
}

fn show_files(out: &mut impl Write, group: &Group) -> io::Result<()> {
    let Some(found) = first_file_difference(&group.old, &group.new) else {
        return Ok(());
    };
    writeln!(out, "  files changed:")?;
    writeln!(out, "    old: {}", file_status(&group.old, FILES))?;
    writeln!(out, "    new: {}", file_status(&group.new, FILES))?;
    match found.content {
        Some(content) => {
            writeln!(out, "  file {}, line {}:", found.path, content.line)?;
            show_lines(out, content)?;
        }
        None => {
            writeln!(out, "  file {}:", found.path)?;
            writeln!(out, "    old: {}", found.old)?;
            writeln!(out, "    new: {}", found.new)?;
        }
    }
    Ok(())
}

fn show_lines(out: &mut impl Write, found: LineDifference) -> io::Result<()> {
    for (side, lines) in [("old", found.old), ("new", found.new)] {
        let lines = if lines.is_empty() {
            "(no more output)".to_owned()
        } else {
            lines.join("\n         ")
        };
        writeln!(out, "    {side}: {lines}")?;
    }
    Ok(())
}

fn end(end: End) -> String {
    match end {
        End::Code(code) => code.to_string(),
        End::Signal(signal) => format!("signal {signal}"),
        End::TimedOut(seconds) => format!("still running after {seconds} s"),
        End::MemoryLimit(mb) => {
            format!("exceeded memory limit ({mb} MiB); raise it with --memory-mb")
        }
    }
}

/// The sample file, or the input as the JSON line that repeats it.
pub(crate) fn describe(input: &ProgramInput) -> String {
    let base = match &input.sample {
        Some(sample) => format!("sample {sample}"),
        None => describe_json(input.to_json()),
    };
    if input.files.is_empty() {
        return base;
    }
    let files = input
        .files
        .keys()
        .map(|name| escape_hidden(name))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{base} (files: {files})")
}

/// Escape invisible characters so a line stays readable and unambiguous.
fn escape_hidden(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for character in text.chars() {
        // Written so that it can be seen and the line still repeats the input.
        if is_hidden(character) {
            for unit in character.encode_utf16(&mut [0; 2]) {
                line.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            line.push(character);
        }
    }
    line
}

/// JSON on one line, cut when it is long.
pub(super) fn describe_json(value: Json) -> String {
    let line = escape_hidden(&canonical(value));
    match line.char_indices().nth(INPUT_WIDTH) {
        Some((cut, _)) => format!("{}… ({} characters)", &line[..cut], line.chars().count()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn end_formats_memory_limit() {
        assert_eq!(
            end(End::MemoryLimit(2048)),
            "exceeded memory limit (2048 MiB); raise it with --memory-mb"
        );
    }

    #[test]
    fn describe_includes_file_keys_when_present() {
        let plain = ProgramInput {
            args: vec!["--sum".into(), "1".into()],
            ..ProgramInput::default()
        };
        assert_eq!(describe(&plain), r#"{"args":["--sum","1"]}"#);

        let with_files = ProgramInput {
            args: vec!["eval".into(), "rules.txt".into()],
            files: BTreeMap::from([("rules.txt".into(), b"a=1\n".to_vec())]),
            ..ProgramInput::default()
        };
        let shown = describe(&with_files);
        assert!(shown.ends_with(" (files: rules.txt)"), "{shown}");

        let sample_with_files = ProgramInput {
            sample: Some("in.txt".into()),
            files: BTreeMap::from([("b.cfg".into(), vec![]), ("a.cfg".into(), vec![])]),
            ..ProgramInput::default()
        };
        assert_eq!(
            describe(&sample_with_files),
            "sample in.txt (files: a.cfg, b.cfg)"
        );
    }
}
