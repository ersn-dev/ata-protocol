//! `ata` alone: prints how the migration stands and what to do next. The work itself is
//! `ata_runtime::status`.

use std::io::{self, Write};

use ata_runtime::{
    diff::Verdict,
    final_report::EndState,
    status::{CheckState, LastCheck, MigrationStatus, ProjectStatus, UnitOverview},
    work::{LastDiff, LastResult},
};
use ata_types::{decisions::Decisions, json::canonical_json, state::Action};

use crate::output::{mode_name, printable};

/// How much of the input of a difference is printed.
const INPUT_WIDTH: usize = 200;

/// Print the status in plain words: the state and the next step first, details after.
pub(crate) fn show(out: &mut impl Write, status: &ProjectStatus) -> io::Result<()> {
    let ProjectStatus::Migration(migration) = status else {
        writeln!(out, "Nothing is set up in this folder.")?;
        writeln!(
            out,
            "Next: ata start --old COMMAND --new COMMAND --inputs FILE"
        )?;
        return writeln!(
            out,
            "Example: ata start --old \"python3 old.py\" --new \"node new.js\" --inputs inputs.jsonl"
        );
    };
    write_head(out, migration)?;
    for unit in &migration.units {
        writeln!(out)?;
        write_unit(out, unit, migration.units.len() > 1)?;
    }
    Ok(())
}

fn write_head(out: &mut impl Write, migration: &MigrationStatus) -> io::Result<()> {
    writeln!(out, "State: {}", migration.state.as_str())?;
    match &migration.next {
        Some(next) => writeln!(out, "Next: {next}")?,
        None if migration.state == CheckState::Checked(EndState::Done) => writeln!(
            out,
            "The behavior check is done. No more ATA checks are needed unless you change the code."
        )?,
        None => {}
    }
    if let Some(line) = &migration.not_shared {
        writeln!(out, "{}", printable(line))?;
    }
    writeln!(
        out,
        "\nMigration: {}, new program in {}",
        printable(&migration.tool),
        printable(&migration.workspace)
    )?;
    write!(out, "Decision mode: {}", mode_name(migration.mode))?;
    match migration.setup_changes {
        0 => writeln!(out)?,
        1 => writeln!(out, "; the setup was replaced once")?,
        count => writeln!(out, "; the setup was replaced {count} times")?,
    }
    if !migration.checkers.is_empty() {
        writeln!(
            out,
            "Checkers of the new program, as a check policy names them:"
        )?;
        for checker in &migration.checkers {
            writeln!(
                out,
                "  {}  version {}  {}",
                printable(&checker.name),
                printable(&checker.version),
                checker.digest
            )?;
        }
    }
    if let Some(note) = &migration.note {
        writeln!(out, "Note from the manifest (its text, not from ATA):")?;
        for line in note.lines() {
            writeln!(out, "  | {}", printable(line))?;
        }
    }
    Ok(())
}

fn write_unit(out: &mut impl Write, unit: &UnitOverview, one_of_many: bool) -> io::Result<()> {
    if let Some(reason) = &unit.unsupported {
        return writeln!(out, "{}: not supported: {}", unit.unit, printable(reason));
    }
    writeln!(out, "{}: {}", unit.unit, unit.state.as_str())?;
    if let Some(next) = unit.next.as_ref().filter(|_| one_of_many) {
        writeln!(out, "  Next: {next}")?;
    }
    if !unit.problems.is_empty() {
        writeln!(out, "  Broken or out of date:")?;
        for problem in &unit.problems {
            writeln!(out, "    - {}", printable(problem))?;
        }
    }
    match &unit.last_check {
        Some(check) => write_check(out, check)?,
        None => writeln!(out, "  Last final check: none yet")?,
    }
    match unit.inputs {
        Some(count) => writeln!(out, "  Inputs: {count} recorded")?,
        None => writeln!(
            out,
            "  Inputs: withheld until the first final check draws the hidden part"
        )?,
    }
    if !unit.never_tried.is_empty() {
        writeln!(out, "  Never tried: {}", unit.never_tried.join(", "))?;
    }
    if !unit.generators.is_empty() {
        writeln!(out, "  Saved generators:")?;
        for generator in &unit.generators {
            writeln!(out, "    {}", printable(generator))?;
        }
    }
    if let Some(diff) = &unit.last_diff {
        write_last_diff(out, diff, unit.hides_inputs)?;
    }
    write_decisions(out, &unit.decisions)
}

fn write_check(out: &mut impl Write, check: &LastCheck) -> io::Result<()> {
    let outcome = if check.passed { "passed" } else { "failed" };
    let at = match check.at.split_once('.') {
        Some((seconds, _)) => format!("{seconds}Z"),
        None => check.at.clone(),
    };
    let stale = match check.stale_reasons.is_empty() {
        true => "",
        false => ", before the latest changes",
    };
    // The sentences after "Passed." or "Failed." name the accepted differences.
    let accepted = check.verdict.split_once('.').map_or("", |(_, rest)| rest);
    let stop = if accepted.is_empty() { "" } else { "." };
    writeln!(
        out,
        "  Last final check: {outcome} at {at}{stale}{stop}{accepted}"
    )?;
    if check.target_unknown && check.stale_reasons.is_empty() {
        writeln!(
            out,
            "    ATA runs no build here, so only ata --final can tell whether the new program is still the same. It does not run again when nothing changed."
        )?;
    }
    writeln!(out, "  Independence: {}", printable(&check.independence))
}

/// The last answer of `ata diff`; only its counts when the policy hides inputs.
fn write_last_diff(out: &mut impl Write, diff: &LastDiff, counts_only: bool) -> io::Result<()> {
    write!(out, "  Last ata diff (a working result, not evidence): ")?;
    match &diff.result {
        LastResult::Compared {
            verdict,
            inputs,
            same,
            different,
            not_checked,
            first,
        } => {
            let result = match verdict {
                Verdict::NoDifference => "no difference",
                Verdict::Difference => "differences",
                Verdict::NotChecked => "result not checked, because not everything was compared",
            };
            writeln!(
                out,
                "{result}; {inputs} inputs: {same} the same, {different} different, {not_checked} not checked"
            )?;
            let Some(first) = first.as_ref().filter(|_| !counts_only) else {
                return Ok(());
            };
            let mut input = canonical_json(&first.input).map_err(io::Error::other)?;
            if let Some((cut, _)) = input.char_indices().nth(INPUT_WIDTH) {
                input.truncate(cut);
                input.push('…');
            }
            writeln!(
                out,
                "    first difference: {} on {} inputs, for example {}",
                printable(&first.differs.join(", ")),
                first.count,
                printable(&input)
            )
        }
        LastResult::Stopped(_) if counts_only => writeln!(out, "it stopped before comparing"),
        LastResult::Stopped(reason) => writeln!(out, "it stopped: {}", printable(reason)),
    }
}

/// What waits for a decision, and what was accepted without the user.
fn write_decisions(out: &mut impl Write, decisions: &Decisions) -> io::Result<()> {
    if let Some(reason) = decisions.recovered {
        writeln!(
            out,
            "  The trusted history starts with a recovery: {}",
            reason.description()
        )?;
    }
    if !decisions.undecided.is_empty() {
        writeln!(out, "  Waiting for a decision:")?;
        for proposal in &decisions.undecided {
            writeln!(
                out,
                "    {} {}: {}",
                proposal.proposal,
                action_words(proposal.action),
                printable(&proposal.reason)
            )?;
        }
    }
    let mut unseen = decisions
        .accepted
        .iter()
        .filter_map(|entry| Some((entry, entry.accepted_by.mode()?)))
        .peekable();
    if unseen.peek().is_some() {
        writeln!(out, "  Accepted without the user:")?;
        for (entry, mode) in unseen {
            writeln!(
                out,
                "    {} {} under {}: {}",
                entry.proposal,
                action_words(entry.action),
                mode_name(mode),
                printable(&entry.reason)
            )?;
        }
    }
    Ok(())
}

const fn action_words(action: Action) -> &'static str {
    match action {
        Action::SetContract => "rules change",
        Action::SetPolicy => "check policy",
        Action::RemoveInputs => "remove inputs",
        Action::ReRecord => "new recording",
    }
}
