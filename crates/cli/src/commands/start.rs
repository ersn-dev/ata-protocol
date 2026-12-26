//! `ata start`: reads the options and prints what was set up, what was recorded and how to go on.
//! The work itself is `ata_runtime::start`.

use std::{
    io::{self, Write},
    path::PathBuf,
};

use ata_runtime::{
    InitOptions, RecordOptions, ToolSource,
    start::{
        AGENTS_LINE, AgentsLine, Commands, DEFAULT_TIMEOUT_SECONDS, MAX_TIMEOUT_SECONDS, StartFrom,
        StartReport, StartRequest,
    },
};
use ata_types::api::{ApiError, UnitStatus};

use super::diff;
use crate::output::{write_init, write_seal_summary};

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
    /// File with one JSON input per line, or `-` for stdin.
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
    /// Record only this unit again.
    #[arg(long, value_name = "UNIT", requires = "again")]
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
    /// How many inputs ATA makes and keeps secret for the final check.
    #[arg(long, value_name = "N", default_value_t = ata_runtime::DEFAULT_SEAL_COUNT,
        help_heading = "Advanced")]
    seal_count: usize,
    /// Make no secret inputs.
    #[arg(long, help_heading = "Advanced")]
    no_seal: bool,
}

impl Start {
    /// The request, with the inputs read.
    pub(crate) fn request(self) -> Result<StartRequest, ApiError> {
        let tool = match (self.tool, self.manifest) {
            (Some(name), _) => Some(ToolSource::Installed(name)),
            (None, path) => path.map(ToolSource::Manifest),
        };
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
        Ok(StartRequest {
            from,
            inputs: diff::read(self.samples, self.inputs)?,
            ignore_files: self.ignore_file,
            readers: self.read_with,
            ignore_stderr: self.ignore_stderr,
            again: self.again,
            part: self.part,
            record: RecordOptions {
                seal_count: if self.no_seal { 0 } else { self.seal_count },
                ..RecordOptions::default()
            },
        })
    }
}

/// Print what was done, what needs attention, and how to go on.
pub(crate) fn show(
    out: &mut impl Write,
    report: &StartReport,
    seal_count: usize,
) -> io::Result<()> {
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
    show_recording(out, report, seal_count)?;
    if let Some(saved) = &report.saved {
        let files = saved.ignore_files.iter();
        let mut options: Vec<_> = files.map(|file| format!("--ignore-file {file}")).collect();
        let readers = saved.readers.iter();
        options.extend(readers.map(|reader| format!("--read-with \"{reader}\"")));
        options.extend(saved.ignore_stderr.then(|| "--ignore-stderr".to_owned()));
        if !options.is_empty() {
            if let Some(first) = report.proposals.first() {
                let ids: Vec<&str> = report
                    .proposals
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
                    "Kept for ata diff: {}. The final check still counts these bytes until you accept {noun} {} (ata show proposal {} && ata decide {} --approve).",
                    options.join(", "),
                    ids.join(", "),
                    first.proposal,
                    first.proposal,
                )?;
            } else {
                writeln!(out, "Kept for ata diff: {}.", options.join(", "))?;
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

fn show_recording(out: &mut impl Write, report: &StartReport, seal_count: usize) -> io::Result<()> {
    let response = &report.run.response;
    for entry in &response.recorded {
        match entry.added {
            Some(1) => writeln!(out, "Recorded 1 input for {}", entry.unit)?,
            Some(added) => writeln!(out, "Recorded {added} inputs for {}", entry.unit)?,
            None => writeln!(out, "Recorded {}", entry.unit)?,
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
    }
    for (unit, result) in &report.run.seals {
        match result {
            Ok(sealed) => write_seal_summary(out, sealed, seal_count)?,
            Err(err) => writeln!(out, "  {unit}: no secret inputs were made: {}", err.message)?,
        }
    }
    for entry in &report.status.units {
        let state = match entry.status {
            UnitStatus::Discovered => "nothing is recorded yet",
            UnitStatus::Recorded => "recorded; the final check has not passed",
            UnitStatus::Verified => "the final check passed",
            UnitStatus::NotSupported => "not part of this migration",
        };
        writeln!(out, "  {}: {state}", entry.unit)?;
    }
    Ok(())
}
