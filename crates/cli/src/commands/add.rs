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
    #[arg(value_name = "FILE")]
    what: String,
    /// Part of the migration, when it has several.
    #[arg(long, value_name = "UNIT")]
    part: Option<String>,
    /// What FILE is.
    #[arg(long = "as", value_enum, default_value_t = Kind::Inputs)]
    kind: Kind,
    /// With `--as generator`: stop running this saved command.
    #[arg(long)]
    remove: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    /// Inputs to record.
    Inputs,
    /// The command of a program that prints inputs for `ata diff`.
    Generator,
}

impl Add {
    /// The request, with the inputs read.
    pub(crate) fn request(self) -> Result<AddRequest, ApiError> {
        let mut files = Vec::new();
        let what = match self.kind {
            Kind::Inputs if self.remove => {
                return Err(invalid_request(
                    "--remove is for a generator: ata add COMMAND --as generator --remove. To take out recorded inputs: ata remove-inputs",
                ));
            }
            Kind::Generator if self.remove => Added::RemovedGenerator(self.what),
            Kind::Inputs => {
                let text = read_text(Path::new(&self.what))?;
                if self.what != "-" {
                    files.push(PathBuf::from(&self.what));
                }
                Added::Inputs(text)
            }
            Kind::Generator if self.what == "-" => {
                return Err(invalid_request(
                    "a generator is a command, such as ata add \"python3 more.py\" --as generator",
                ));
            }
            Kind::Generator => Added::Generator(self.what),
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
