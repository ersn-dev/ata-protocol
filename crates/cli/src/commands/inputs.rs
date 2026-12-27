//! `ata inputs`: prints the recorded inputs that may be shown, with their ids. The work itself is
//! `ata_runtime::inputs`.

use std::io::{self, Write};

use ata_runtime::inputs::{InputBody, UnitInputList};

use super::diff::describe_json;

/// Print the inputs of every listed unit.
pub(crate) fn show(out: &mut impl Write, units: &[UnitInputList]) -> io::Result<()> {
    if units.is_empty() {
        writeln!(out, "This migration has no parts yet; run ata start first")?;
    }
    let mut is_cut = false;
    for list in units {
        let unit = &list.unit;
        if list.withheld {
            writeln!(
                out,
                "{unit}: no input is listed yet, because the policy hides some of them and the first final check chooses which. Run it: ata --final {unit}"
            )?;
            continue;
        }
        let noun = match list.inputs.len() {
            0 => {
                writeln!(
                    out,
                    "{unit}: there is no recorded input to list; to record some: ata add FILE --part {unit}"
                )?;
                continue;
            }
            1 => "input",
            _ => "inputs",
        };
        writeln!(out, "{unit}: {} recorded {noun}", list.inputs.len())?;
        for recorded in &list.inputs {
            let (body, sample) = match &recorded.input {
                InputBody::Program(input) => (input.to_json(), input.sample.as_ref()),
                InputBody::Scenario(body) => (body.clone(), None),
            };
            let line = describe_json(body);
            // JSON itself ends with a brace.
            is_cut |= !line.ends_with('}');
            write!(out, "  {}  {line}", recorded.scenario_id)?;
            if let Some(sample) = sample {
                write!(out, "  (sample {sample})")?;
            }
            writeln!(out)?;
        }
    }
    if is_cut {
        writeln!(out, "Long inputs are cut here; --json holds them whole.")?;
    }
    Ok(())
}
