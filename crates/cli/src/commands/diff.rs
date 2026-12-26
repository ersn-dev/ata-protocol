//! `ata diff OLD NEW`: reads the inputs and prints the comparison for a person or an agent. The
//! comparison itself is `ata_runtime::diff`.

use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};

use ata_runtime::diff::{
    DiffReport, End, Group, LineDifference, ProgramInput, Stream, file_status, first_difference,
    first_file_difference, is_hidden, read_inputs, read_samples,
};
use ata_types::api::ApiError;

use crate::{invalid_request, output::canonical};

/// How many groups and unchecked inputs are printed; `--json` holds all of them.
const SHOWN: usize = 10;
/// How much of an input is printed on its line.
const INPUT_WIDTH: usize = 200;
/// How many changed files are named for each program.
const FILES: usize = 6;

/// The inputs named on the command line: samples first, then the JSON lines.
pub(crate) fn read(
    samples: Option<PathBuf>,
    inputs: Option<PathBuf>,
) -> Result<Vec<ProgramInput>, ApiError> {
    let mut all = match samples {
        Some(directory) => read_samples(&directory)?,
        None => Vec::new(),
    };
    if let Some(path) = inputs {
        let text = if path.as_os_str() == "-" {
            io::read_to_string(io::stdin())
        } else {
            fs::read_to_string(&path)
        }
        .map_err(|err| invalid_request(&format!("inputs {}: {err}", path.display())))?;
        all.extend(read_inputs(&text)?);
    }
    Ok(all)
}

/// Print what was compared, one example per group of differences, and the next step.
pub(crate) fn show(out: &mut impl Write, report: &DiffReport) -> io::Result<()> {
    let made = report.inputs.len() - report.given;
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
    let made = match made {
        0 => String::new(),
        _ => format!(
            " and {made} made from {}",
            if report.given == 1 { "it" } else { "them" }
        ),
    };
    writeln!(
        out,
        "Compared {} {noun}{made}: {}",
        report.given,
        parts.join(", ")
    )?;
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
    writeln!(out, "  smallest input: {}", describe(report.example(group)))?;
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
    }
}

/// The sample file, or the input as the JSON line that repeats it.
fn describe(input: &ProgramInput) -> String {
    if let Some(sample) = &input.sample {
        return format!("sample {sample}");
    }
    let mut line = String::new();
    for character in canonical(input.to_json()).chars() {
        // Written so that it can be seen and the line still repeats the input.
        if is_hidden(character) {
            for unit in character.encode_utf16(&mut [0; 2]) {
                line.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            line.push(character);
        }
    }
    match line.char_indices().nth(INPUT_WIDTH) {
        Some((cut, _)) => format!("{}… ({} characters)", &line[..cut], line.chars().count()),
        None => line,
    }
}
