//! The prompt of `ata recover`: what the pinned copy from before the recovery runs, and whether to
//! pin it again.

use std::io::{self, BufRead, Write};

use ata_runtime::recovery::{Pinned, PinnedCopy, Recovered, Recovery};
use ata_types::api::ApiError;

use crate::{invalid_request, io_failure, output::printable};

/// Starts the new history and pins the copy that was shown.
const RECOVER: &str = "recover";
/// Starts the new history without a pinned copy.
const RECOVER_ONLY: &str = "recover-only";

/// Show what the recovery means and carry out what the person typed.
pub(crate) fn confirm(
    recovery: Recovery,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
) -> Result<Recovered, ApiError> {
    ask(prompt, &recovery).map_err(io_failure)?;
    let mut typed = String::new();
    input.read_line(&mut typed).map_err(io_failure)?;
    match typed.trim_end_matches(['\r', '\n']) {
        RECOVER => recovery.confirm(true),
        RECOVER_ONLY if matches!(recovery.pinned, Pinned::Readable(_)) => recovery.confirm(false),
        _ => Err(invalid_request("not confirmed; nothing recorded")),
    }
}

fn ask(out: &mut impl Write, recovery: &Recovery) -> io::Result<()> {
    writeln!(
        out,
        "Recovery starts a new trusted history. Earlier proposals, decisions, baselines and gates lose authority; the first baseline of each unit will need approval."
    )?;
    let tool = printable(&recovery.tool);
    let source = recovery.source.as_deref().unwrap_or("none fixed");
    writeln!(
        out,
        "\nThe session in .ata/session.json:\n  folder of the new program: {}\n  target: {}\n  source: {}",
        printable(&recovery.workspace),
        printable(&recovery.target),
        printable(source)
    )?;
    match &recovery.pinned {
        Pinned::Live(runs) => {
            writeln!(
                out,
                "\nThis migration was set up with --no-snapshot, so there is no pinned copy: ATA runs the live files of {tool}, as they are when it runs them. Check what the live files run now:"
            )?;
            show_runs(out, runs)?;
            write!(out, "Type {RECOVER} to continue: ")?;
        }
        Pinned::Unusable(reason) => {
            writeln!(
                out,
                "\nThe pinned copy of {tool} cannot be used: {}.\nAfter the recovery nothing runs until you have checked {tool} as it is now and pinned it: ata snapshot",
                printable(reason)
            )?;
            write!(out, "Type {RECOVER} to continue: ")?;
        }
        Pinned::Readable(copy) => {
            writeln!(
                out,
                "\nATA runs this migration from a pinned copy of {tool}. The history that names this copy is not trusted, so anyone can have put another one there. Check that it is yours:"
            )?;
            show_copy(out, copy)?;
            writeln!(
                out,
                "\nIf it is, type {RECOVER}: the new history pins this copy again.\nIf it is not, type {RECOVER_ONLY}: nothing of it runs, and you pin {tool} as it is now with ata snapshot."
            )?;
            write!(out, "Type {RECOVER} or {RECOVER_ONLY} to continue: ")?;
        }
    }
    out.flush()
}

/// Everything here comes from files that anyone can have changed, so nothing is cut.
fn show_copy(out: &mut impl Write, copy: &PinnedCopy) -> io::Result<()> {
    show_runs(out, &copy.runs)?;
    writeln!(out, "  the whole manifest: {}", copy.manifest)?;
    match &copy.differences {
        Ok(none) if none.is_empty() => {
            writeln!(
                out,
                "  The copy is the same as the files that are there now. Both may have been changed, so this does not show that they are yours: go on only if you know these commands."
            )
        }
        Ok(differences) => {
            writeln!(out, "  The copy DIFFERS from the files that are there now:")?;
            for difference in differences {
                writeln!(out, "    {}", printable(difference))?;
            }
            Ok(())
        }
        Err(reason) => writeln!(
            out,
            "  ATA cannot compare the copy with the files that are there now: {}",
            printable(reason)
        ),
    }
}

fn show_runs(out: &mut impl Write, runs: &[(String, String)]) -> io::Result<()> {
    for (name, line) in runs {
        writeln!(out, "  {}: {}", printable(name), printable(line))?;
    }
    Ok(())
}

/// What the recovery did, and the next step.
pub(crate) fn show(out: &mut impl Write, recovered: &Recovered) -> io::Result<()> {
    writeln!(
        out,
        "Recovered: {}",
        recovered.response.recovered.description()
    )?;
    if recovered.pinned {
        writeln!(out, "Pinned again: the copy shown above")?;
    }
    writeln!(out, "Next: {}", recovered.next)
}
