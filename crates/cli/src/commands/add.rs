//! `ata add`: reads the inputs and prints what was added. The work itself is `ata_runtime::add`.

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

use ata_runtime::add::{AddReport, AddRequest, Added};
use ata_types::api::ApiError;
use clap::ValueEnum;

use super::diff::read_text;
use crate::invalid_request;

#[derive(clap::Args)]
pub(crate) struct Add {
    /// File with one input per line, or `-` for stdin. With `--as generator`, a command.
    #[arg(
        value_name = "FILE",
        required_unless_present = "record",
        conflicts_with = "record"
    )]
    pub(crate) what: Option<String>,
    /// Part of the migration, when it has several.
    #[arg(long, value_name = "UNIT")]
    pub(crate) part: Option<String>,
    /// What FILE is.
    #[arg(long = "as", value_enum, default_value_t = Kind::Inputs)]
    kind: Kind,
    /// With `--as generator`: stop running this saved command.
    #[arg(long, conflicts_with = "record")]
    remove: bool,
    /// Capture inputs by proxying HTTP traffic or shimming CLI calls to the old program.
    #[arg(long)]
    pub(crate) record: bool,
    /// Write deduplicated captured inputs as JSONL to FILE (or `-` for stdout) without modifying migration state.
    #[arg(
        long,
        value_name = "FILE",
        requires = "record",
        conflicts_with = "what"
    )]
    pub(crate) out: Option<PathBuf>,
    /// HTTP mode only: combine all captured requests from the run into one multi-step scenario.
    #[arg(long, requires = "record", conflicts_with = "what")]
    pub(crate) sequence: bool,
    /// HTTP mode only: proxy to an already-running HTTP server instead of launching the app.
    #[arg(long, value_name = "URL", requires = "record", conflicts_with = "what")]
    pub(crate) upstream: Option<String>,
    /// HTTP mode only: loopback port for the local reverse proxy (0 for ephemeral).
    #[arg(
        long,
        value_name = "PORT",
        requires = "record",
        conflicts_with = "what"
    )]
    pub(crate) port: Option<u16>,
    /// One-shot command to run while recording (receives ATA_RECORD_URL or ATA_RECORD_CMD).
    #[arg(
        last = true,
        requires = "record",
        conflicts_with = "what",
        value_name = "COMMAND"
    )]
    pub(crate) command: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    /// Inputs to record.
    Inputs,
    /// The command of a program that prints inputs for `ata diff`.
    Generator,
}

impl Add {
    /// Whether `--as generator` was selected.
    pub(crate) fn is_generator(&self) -> bool {
        matches!(self.kind, Kind::Generator)
    }

    /// The request, with the inputs read.
    pub(crate) fn request(self) -> Result<AddRequest, ApiError> {
        let what_arg = self
            .what
            .ok_or_else(|| invalid_request("missing FILE argument"))?;
        let mut files = Vec::new();
        let what = match self.kind {
            Kind::Inputs if self.remove => {
                return Err(invalid_request(
                    "--remove is for a generator: ata add COMMAND --as generator --remove. To take out recorded inputs: ata remove-inputs",
                ));
            }
            Kind::Generator if self.remove => Added::RemovedGenerator(what_arg),
            Kind::Inputs => {
                let text = read_text(Path::new(&what_arg))?;
                if what_arg != "-" {
                    files.push(PathBuf::from(&what_arg));
                }
                Added::Inputs(text)
            }
            Kind::Generator if what_arg == "-" => {
                return Err(invalid_request(
                    "a generator is a command, such as ata add \"python3 more.py\" --as generator",
                ));
            }
            Kind::Generator => Added::Generator(what_arg),
        };
        Ok(AddRequest {
            part: self.part,
            what,
            files,
        })
    }
}

/// Print what was added and the next step.
pub(crate) fn show(out: &mut impl Write, report: &AddReport) -> io::Result<()> {
    let part = &report.part;
    match &report.inputs {
        Some(inputs) => {
            let noun = if inputs.added == 1 { "input" } else { "inputs" };
            write!(out, "Recorded {} new {noun} for {part}", inputs.added)?;
            if inputs.known > 0 {
                write!(out, "; {} known before", inputs.known)?;
            }
            if report.repeated > 0 {
                write!(out, "; {} given more than once", report.repeated)?;
            }
            writeln!(out)?;
        }
        None if report.removed => writeln!(
            out,
            "Removed the generator for {part}. Inputs that ata diff made with it before were never recorded."
        )?,
        None if report.next.starts_with("ata --final") => writeln!(
            out,
            "Saved the generator for {part}. ata --final will run it."
        )?,
        None => writeln!(
            out,
            "Saved the generator for {part}. ata diff and ata --final will run it."
        )?,
    }
    for note in &report.notes {
        writeln!(out, "Note: {note}")?;
    }
    writeln!(out, "Next: {}", report.next)
}
