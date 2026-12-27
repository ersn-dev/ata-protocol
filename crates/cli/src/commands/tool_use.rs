//! The tool-use log on the side of the command line: one line for each finished daily command, and
//! its section in the final report. The log itself is `ata_runtime::tool_log`.

use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

use ata_runtime::{
    RuntimeConfig,
    tool_log::{self, LoggedCommand, Outcome, ToolUse},
};
use ata_types::api::ApiError;

use super::final_check::Audience;
use crate::output::printable;

/// How many of the failed checks the text shows.
const SHOWN_CHECKS: usize = 5;

/// How a daily command ended, and the unit it was for when there was one.
pub(crate) struct Finished {
    pub(crate) outcome: Outcome,
    pub(crate) unit: Option<String>,
}

impl Finished {
    pub(crate) fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            unit: None,
        }
    }

    /// Name the unit when the command was for exactly one.
    pub(crate) fn of(outcome: Outcome, mut units: Vec<String>) -> Self {
        let last = units.pop();
        Self {
            outcome,
            unit: last.filter(|_| units.is_empty()),
        }
    }
}

/// Run a daily command and log how it ended. A log that cannot be written changes nothing.
pub(crate) fn logged(
    command: LoggedCommand,
    project: &Path,
    config: &RuntimeConfig,
    run: impl FnOnce() -> Result<Finished, ApiError>,
) -> Result<ExitCode, ApiError> {
    let finished = run();
    let (unit, outcome) = match &finished {
        Ok(finished) => (finished.unit.as_deref(), finished.outcome),
        Err(_) => (None, Outcome::Error),
    };
    let _ = tool_log::record(project, config, command, unit, outcome);
    finished.map(|_| match outcome {
        Outcome::Ok => ExitCode::SUCCESS,
        Outcome::Failed | Outcome::Waiting => ExitCode::FAILURE,
        Outcome::Incomplete | Outcome::Error => ExitCode::from(2),
    })
}

/// Print the section about the tools at the end of the final report. It holds nothing that is
/// hidden, so both audiences read the same.
pub(crate) fn show(
    out: &mut impl Write,
    tool_use: &ToolUse,
    _audience: Audience,
) -> io::Result<()> {
    if !tool_use.commands.is_empty() {
        writeln!(
            out,
            "\nTools used before this check (a working record in .ata/work that is not protected):"
        )?;
        for entry in &tool_use.commands {
            write!(
                out,
                "  {}: {}",
                entry.command.as_str(),
                counted(entry.runs, "run")
            )?;
            if entry.failed > 0 {
                write!(out, ", {} found a problem", entry.failed)?;
            }
            if entry.errors > 0 {
                write!(out, ", {} stopped with an error", entry.errors)?;
            }
            writeln!(out)?;
        }
    }
    let checks = &tool_use.after_failed_checks;
    let earlier = checks.len().saturating_sub(SHOWN_CHECKS);
    if earlier > 0 {
        writeln!(
            out,
            "{} before these: see --json",
            counted(earlier as u64, "failed check")
        )?;
    }
    for check in &checks[earlier..] {
        write!(out, "After the failed check at {}", printable(&check.at))?;
        if let Some(unit) = &check.unit {
            write!(out, " of {}", printable(unit))?;
        }
        let then = check.then.iter();
        let then: Vec<_> = then
            .map(|(command, runs)| format!("{} {runs}", command.as_str()))
            .collect();
        match then.is_empty() {
            true => writeln!(out, ": no logged command")?,
            false => writeln!(out, ": {}", then.join(", "))?,
        }
    }
    if !tool_use.added.is_empty() {
        writeln!(
            out,
            "\nAdded to this project (ATA cannot know who wrote them):"
        )?;
        for tool in &tool_use.added {
            writeln!(out, "  {}: {}", tool.kind.as_str(), printable(&tool.name))?;
        }
    }
    Ok(())
}

fn counted(count: u64, what: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {what}{plural}")
}
