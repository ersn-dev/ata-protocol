//! `ata --show-hidden`: prints the hidden inputs and results for a person in a terminal. The work
//! itself is `ata_runtime::hidden`.

use std::io::{self, Write};

use ata_runtime::{
    final_report::DiffExample,
    hidden::{HiddenInput, HiddenResults, HiddenUnit},
    inputs::InputBody,
};

use crate::output::{canonical, printable};

/// Print the hidden part of every listed unit.
pub(crate) fn show(out: &mut impl Write, units: &[HiddenUnit]) -> io::Result<()> {
    writeln!(
        out,
        "Hidden inputs are for you only. Do not paste them to an agent."
    )?;
    for unit in units {
        show_unit(out, unit)?;
    }
    Ok(())
}

fn show_unit(out: &mut impl Write, unit: &HiddenUnit) -> io::Result<()> {
    let name = printable(&unit.unit);
    writeln!(out, "\n{name}:")?;
    if !unit.stale_reasons.is_empty() {
        let reasons = unit.stale_reasons.join("; ");
        writeln!(out, "Out of date: {}", printable(&reasons))?;
        writeln!(out, "What follows is from before that change.")?;
    }
    if unit.target_unknown {
        writeln!(
            out,
            "Only a build could tell whether the new program changed since this check. Only \
             `ata --final` can tell, and it does not run again when nothing changed."
        )?;
    }
    match &unit.results {
        HiddenResults::NoCheck => writeln!(
            out,
            "No final check has run yet. `ata --final {name}` runs one."
        ),
        HiddenResults::NothingHidden => writeln!(out, "The last final check hid no input."),
        HiddenResults::NotOnThisMachine => writeln!(
            out,
            "The last final check hid inputs, but its results are not on this machine."
        ),
        HiddenResults::Shown {
            at,
            passed,
            ran,
            inputs,
        } => {
            let verdict = if *passed { "passed" } else { "failed" };
            writeln!(out, "The final check of {} {verdict}.", printable(at))?;
            let count = inputs.len();
            let noun = if count == 1 { "input" } else { "inputs" };
            writeln!(out, "{count} hidden {noun}.")?;
            if !ran {
                writeln!(out, "The check ended before it ran them.")?;
            }
            for input in inputs {
                show_input(out, input, *ran)?;
            }
            Ok(())
        }
    }
}

fn show_input(out: &mut impl Write, input: &HiddenInput, ran: bool) -> io::Result<()> {
    writeln!(out, "\n  {}", printable(&input.scenario_id))?;
    match &input.input {
        InputBody::Program(program) => {
            if let Some(sample) = &program.sample {
                writeln!(out, "  sample: {}", printable(sample))?;
            }
            writeln!(out, "  input: {}", printable(&canonical(program.to_json())))?;
        }
        InputBody::Scenario(body) => {
            writeln!(out, "  input: {}", printable(&canonical(body.clone())))?;
        }
    }
    for difference in &input.differences {
        show_difference(out, "differs", difference)?;
    }
    for difference in &input.accepted {
        show_difference(out, "differs, accepted by a rule or setting", difference)?;
    }
    for reason in &input.incomplete {
        writeln!(out, "  incomplete: {}", printable(reason))?;
    }
    if ran && input.differences.is_empty() && input.incomplete.is_empty() {
        writeln!(out, "  no difference that fails the check")?;
    }
    Ok(())
}

fn show_difference(out: &mut impl Write, head: &str, difference: &DiffExample) -> io::Result<()> {
    writeln!(
        out,
        "  {head}: {} ({})",
        printable(&difference.location),
        difference.kind
    )?;
    if let Some(expected) = &difference.expected {
        writeln!(out, "    expected: {}", printable(&expected.text))?;
    }
    if let Some(actual) = &difference.actual {
        writeln!(out, "    actual: {}", printable(&actual.text))?;
    }
    Ok(())
}
