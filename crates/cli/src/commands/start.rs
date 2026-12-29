//! `ata start`: reads the options and prints what was set up, what was recorded and how to go on.
//! The work itself is `ata_runtime::start`.

use std::{
    io::{self, Write},
    path::PathBuf,
};

use ata_host::MAX_MEMORY_MB;
use ata_runtime::{
    InitOptions, ToolSource,
    diff::read_samples,
    response,
    start::{
        AGENTS_LINE, AgentsLine, Commands, DEFAULT_MEMORY_MB, DEFAULT_TIMEOUT_SECONDS, Inputs,
        MAX_TIMEOUT_SECONDS, StartFrom, StartReport, StartRequest,
    },
};
use ata_types::api::{ApiError, UnitStatus};

use super::diff::read_text;
use crate::output::{mode_name, write_init};

#[derive(clap::Args)]
pub(crate) struct Start {
    /// Command of the program that defines the behavior.
    #[arg(long, value_name = "COMMAND", requires = "new")]
    old: Option<String>,
    /// Command of the program that must behave the same. It need not exist yet.
    #[arg(long, value_name = "COMMAND", requires = "old")]
    new: Option<String>,
    /// Command that builds the new program, run in its folder.
    #[arg(long, value_name = "COMMAND", requires = "old")]
    build: Option<String>,
    /// File or folder that both programs read; `*` stands for anything but `/`. Can be repeated.
    #[arg(long, value_name = "PATH", requires = "old")]
    shared: Vec<String>,
    /// File with one JSON input per line, or `-` for stdin. With a manifest that exists, scenario
    /// bodies; `ata add --help` shows some.
    #[arg(long, value_name = "FILE")]
    inputs: Option<PathBuf>,
    /// Folder whose files are given on stdin, one input each.
    #[arg(long, value_name = "DIR")]
    samples: Option<PathBuf>,
    /// Folder, or only file, of the old program, when its command does not show it.
    #[arg(long, value_name = "PATH", requires = "old")]
    old_dir: Option<PathBuf>,
    /// Folder of the new program, when its command does not show it.
    #[arg(long, value_name = "DIR", requires = "old")]
    new_dir: Option<PathBuf>,
    /// Variable that both programs get besides PATH. Can be repeated.
    #[arg(long, value_name = "NAME", requires = "old")]
    pass_env: Vec<String>,
    /// Time limit for each run, in seconds [default: 10]
    #[arg(long, value_name = "N", requires = "old",
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_TIMEOUT_SECONDS)))]
    timeout_seconds: Option<u32>,
    /// Resident memory limit per process tree, in MiB; 0 disables the limit [default: 1024]
    #[arg(long, value_name = "N", requires = "old",
        value_parser = clap::value_parser!(u64).range(0..=MAX_MEMORY_MB))]
    memory_mb: Option<u64>,
    /// `ata diff` does not count changes of this file or folder. Can be repeated.
    #[arg(long, value_name = "PATH")]
    ignore_file: Vec<PathBuf>,
    /// `ata diff` compares what a command shows of a file. Can be repeated.
    #[arg(long, value_name = "FILE=COMMAND")]
    read_with: Vec<String>,
    /// `ata diff` does not count differences in stderr.
    #[arg(long)]
    ignore_stderr: bool,
    /// Record the original again after it changed, or (with --old and --new) update the setup of
    /// a migration set up from two commands.
    #[arg(long, conflicts_with_all = ["tool", "manifest", "inputs", "samples"])]
    again: bool,
    /// With --again, record only this unit again. With --inputs, the unit that they are for, when
    /// the manifest has several.
    #[arg(long, value_name = "UNIT")]
    part: Option<String>,
    /// Installed tool that names both programs.
    #[arg(long, conflicts_with_all = ["old", "manifest"], requires = "workspace",
        help_heading = "With a manifest that exists")]
    tool: Option<String>,
    /// Tool manifest in the project that names both programs.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with = "old",
        requires = "workspace",
        help_heading = "With a manifest that exists"
    )]
    manifest: Option<PathBuf>,
    /// Folder of the new program.
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with = "old",
        help_heading = "With a manifest that exists"
    )]
    workspace: Option<String>,
    /// One of the targets in the manifest; required when it has several.
    #[arg(
        long,
        requires = "workspace",
        help_heading = "With a manifest that exists"
    )]
    target: Option<String>,
    /// Use only this source of the manifest.
    #[arg(
        long,
        requires = "workspace",
        help_heading = "With a manifest that exists"
    )]
    source: Option<String>,
    /// Do not keep a copy of the tool in `.ata/objects`.
    #[arg(long, requires = "workspace", help_heading = "Advanced")]
    no_snapshot: bool,
}

impl Start {
    /// The request, with the inputs read.
    pub(crate) fn request(self) -> Result<StartRequest, ApiError> {
        let tool = match (self.tool, self.manifest) {
            (Some(name), _) => Some(ToolSource::Installed(name)),
            (None, path) => path.map(ToolSource::Manifest),
        };
        if self.workspace.is_some() && tool.is_none() {
            return Err(crate::invalid_request(
                "--workspace requires --tool NAME or --manifest PATH",
            ));
        }
        let from = if let (Some(old), Some(new)) = (self.old, self.new) {
            StartFrom::Commands(Commands {
                old,
                new,
                build: self.build,
                shared: self.shared,
                old_dir: self.old_dir,
                new_dir: self.new_dir,
                pass_env: self.pass_env,
                timeout_seconds: self.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS),
                memory_mb: self.memory_mb.unwrap_or(DEFAULT_MEMORY_MB),
            })
        } else if let (Some(tool), Some(workspace)) = (tool, self.workspace) {
            StartFrom::Tool(InitOptions {
                tool,
                source: self.source,
                target: self.target,
                workspace,
                snapshot: !self.no_snapshot,
            })
        } else {
            StartFrom::Saved
        };
        let samples = match &self.samples {
            Some(directory) => read_samples(directory)?,
            None => Vec::new(),
        };
        let lines = self.inputs.as_deref().map(read_text).transpose()?;
        let mut inputs = Inputs::new(samples, lines.as_deref())?;
        inputs.files = self.inputs.into_iter().chain(self.samples).collect();
        if self.part.is_some() && !self.again && lines.is_none() {
            return Err(crate::invalid_request(
                "--part names the part that --again records or that --inputs are for; give one of them",
            ));
        }
        Ok(StartRequest {
            from,
            inputs,
            ignore_files: self.ignore_file,
            readers: self.read_with,
            ignore_stderr: self.ignore_stderr,
            again: self.again,
            part: self.part,
        })
    }
}

/// Print what was done, what needs attention, and how to go on.
pub(crate) fn show(out: &mut impl Write, report: &StartReport) -> io::Result<()> {
    if let Some(defaults) = &report.defaults {
        write_init(
            out,
            &report.session.workspace,
            &defaults.sources,
            &defaults.checkers,
            defaults.snapshot_digest.as_deref(),
            &report.session.target,
        )?;
    } else if report.created {
        writeln!(
            out,
            "Set up. The manifest is {}; commit it with the folder it is in.",
            report.session.tool_reference()
        )?;
    } else if report.setup_changed {
        writeln!(
            out,
            "Updated the setup in {} (changed {} time(s) since start).",
            report.session.tool_reference(),
            report.status.tool.replacement_count
        )?;
    } else {
        writeln!(
            out,
            "This folder has a migration, set up from {}.",
            report.session.tool_reference()
        )?;
        if report.status.tool.snapshot_replaced {
            writeln!(
                out,
                "  setup changed {} time(s) since start",
                report.status.tool.replacement_count
            )?;
        }
    }
    if let Some(folders) = &report.folders {
        writeln!(out, "  old program: {}", folders.old)?;
        writeln!(out, "  new program: {}", folders.new)?;
        let shared = match folders.shared.is_empty() {
            true => "nothing else".to_owned(),
            false => folders.shared.join(", "),
        };
        writeln!(out, "  both get: {shared}")?;
    }
    if !report.variables.is_empty() {
        writeln!(
            out,
            "  variables: {}, and no others",
            report.variables.join(", ")
        )?;
    }
    if let (Some(build), Some(folders)) = (&report.build, &report.folders) {
        writeln!(out, "  build: {build} (runs in {})", folders.new)?;
    }
    show_recording(out, report)?;
    if let Some(saved) = &report.saved {
        let files = saved.ignore_files.iter();
        let mut options: Vec<_> = files.map(|file| format!("--ignore-file {file}")).collect();
        let readers = saved.readers.iter();
        options.extend(readers.map(|reader| format!("--read-with \"{reader}\"")));
        options.extend(saved.ignore_stderr.then(|| "--ignore-stderr".to_owned()));
        if !options.is_empty() {
            let (accepted, waiting): (Vec<_>, Vec<_>) = report
                .proposals
                .iter()
                .partition(|entry| entry.accepted_by.is_some());
            // With a manifest that ATA did not write, ata diff compares by the approved rules too.
            let (kept, counts) = match &report.folders {
                Some(_) => ("Kept for ata diff", "The final check still counts"),
                None => ("Asked for", "ata diff and the final check still count"),
            };
            if waiting.is_empty() && accepted.is_empty() {
                writeln!(out, "{kept}: {}.", options.join(", "))?;
            } else if accepted.is_empty() {
                let ids: Vec<&str> = waiting
                    .iter()
                    .map(|entry| entry.proposal.as_str())
                    .collect();
                let noun = if ids.len() == 1 {
                    "proposal"
                } else {
                    "proposals"
                };
                writeln!(
                    out,
                    "{kept}: {}. {counts} these bytes until you accept {noun} {} with ata decide.",
                    options.join(", "),
                    ids.join(", "),
                )?;
                for entry in &waiting {
                    if let Some(rejected) = &entry.rejected_before {
                        writeln!(
                            out,
                            "  proposal {} waits because you rejected {rejected} in this unit",
                            entry.proposal
                        )?;
                    }
                }
            } else {
                writeln!(out, "{kept}: {}.", options.join(", "))?;
                for entry in &accepted {
                    let mode = mode_name(entry.accepted_by.expect("accepted entry has a mode"));
                    writeln!(
                        out,
                        "  proposal {} took effect at once under decision mode {mode}, without the user",
                        entry.proposal
                    )?;
                }
                for entry in &waiting {
                    write!(
                        out,
                        "  proposal {} ({}) waits for ata decide; the final check still counts these bytes until you accept it",
                        entry.proposal, entry.unit
                    )?;
                    if let Some(rejected) = &entry.rejected_before {
                        write!(
                            out,
                            " (it waits because you rejected {rejected} in this unit)"
                        )?;
                    }
                    writeln!(out)?;
                }
            }
        }
    }
    match &report.agents_line {
        AgentsLine::Added => writeln!(out, "Added to AGENTS.md: {AGENTS_LINE}")?,
        AgentsLine::Present => {}
        AgentsLine::NotWritten(reason) => writeln!(
            out,
            "AGENTS.md was not changed: {reason}. Add this line to it: {AGENTS_LINE}"
        )?,
    }
    for warning in &report.warnings {
        writeln!(out, "Warning: {warning}")?;
    }
    writeln!(out, "\nHow to go on:")?;
    for line in report.guide() {
        writeln!(out, "- {line}")?;
    }
    writeln!(out, "\nNext: {}", report.next)
}

fn show_recording(out: &mut impl Write, report: &StartReport) -> io::Result<()> {
    let response = &report.run.response;
    for entry in &response.recorded {
        match entry.added {
            Some(1) => writeln!(out, "Recorded 1 input for {}", entry.unit)?,
            Some(added) => writeln!(out, "Recorded {added} inputs for {}", entry.unit)?,
            None => writeln!(out, "Recorded {}", entry.unit)?,
        }
        if let Some(proposal) = &entry.proposal
            && let Some(mode) = report
                .status
                .units
                .iter()
                .find(|unit| unit.unit == entry.unit)
                .and_then(|unit| {
                    unit.decisions
                        .accepted
                        .iter()
                        .find(|accepted| accepted.proposal == *proposal)
                })
                .and_then(|accepted| accepted.accepted_by.mode())
        {
            writeln!(
                out,
                "  proposal {proposal} took effect under decision mode {}, without the user",
                mode_name(mode)
            )?;
        }
    }
    for unit in &response.unchanged {
        writeln!(out, "Nothing new for {unit}")?;
    }
    if report.repeated > 0 {
        writeln!(
            out,
            "  {} of the given inputs were repeated",
            report.repeated
        )?;
    }
    for entry in &response.pending {
        writeln!(
            out,
            "Not recorded for {}: {}. Proposal {} waits for a decision.",
            entry.unit, entry.reason, entry.proposal
        )?;
        if let Some(rejected) = &entry.rejected_before {
            writeln!(
                out,
                "  it waits because you rejected {rejected} in this unit"
            )?;
        }
    }
    for entry in &report.status.units {
        let state = match entry.status {
            UnitStatus::Discovered => "nothing is recorded yet",
            UnitStatus::Recorded => "recorded; the final check has not passed",
            UnitStatus::Verified => "the final check passed",
            UnitStatus::NotSupported => "not part of this migration",
        };
        write!(out, "  {}: {state}", entry.unit)?;
        if entry.status == UnitStatus::Verified
            && entry
                .decisions
                .accepted
                .iter()
                .any(|accepted| accepted.accepted_by.mode().is_some())
        {
            let full = response::verdict(true, &entry.decisions, false);
            let note = full.strip_prefix("Passed. ").unwrap_or(&full);
            write!(out, " — {note}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}
