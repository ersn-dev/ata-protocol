//! Plain-words rendering of `ata --final` reports for people (TTY) and agents (non-TTY).

use std::io::{self, Write};

use ata_runtime::final_report::{
    AcceptedGroup, DiffExample, DifferenceCause, DifferenceGroup, EndState, FinalReport,
    FinalUnitReport, TypeOnlyField,
};
use ata_types::{
    api::{IsolationMethod, ToolOrigin},
    decisions::{AcceptedBy, AcceptedProposal, Decisions},
    independence::SealedSummary,
    sides::MadeFrom,
    state::Action,
};

use crate::output::{format_comparison_in_force, mode_name, printable, write_checks};

const DONE_LINE: &str = "Behavior check done. Do not run it again. Finish anything else the person asked for, then report.";
const WAITING_LINE: &str =
    "Nothing left for the agent to fix; the person needs to decide waiting proposals.";
/// How many fields checked by type only are named without `--verbose`.
const MAX_TYPE_ONLY_PATHS: usize = 5;

/// Who reads the rendered `ata --final` report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Audience {
    /// Interactive human reader (TTY).
    Person,
    /// Non-interactive caller or agent (non-TTY).
    Agent,
}

/// Render a [`FinalReport`] in plain words for `audience`, adding technical details only when
/// `verbose` is true.
pub(crate) fn write_final_report(
    out: &mut impl Write,
    report: &FinalReport,
    audience: Audience,
    verbose: bool,
) -> io::Result<()> {
    for (index, unit) in report.units.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        match audience {
            Audience::Agent => write_agent_unit(out, unit, verbose)?,
            Audience::Person => write_person_unit(out, unit, verbose)?,
        }
    }
    if let Some(line) = &report.not_shared {
        writeln!(out, "{}", printable(line))?;
    }
    match &report.tool_use {
        Some(tool_use) => super::tool_use::show(out, tool_use, audience),
        None => Ok(()),
    }
}

fn plain_action(action: Action) -> &'static str {
    match action {
        Action::SetContract => "rules change",
        Action::SetPolicy => "check policy",
        Action::RemoveInputs => "remove inputs",
        Action::ReRecord => "new recording",
    }
}

fn plain_accepted_by(by: AcceptedBy, audience: Audience) -> &'static str {
    match by {
        AcceptedBy::User => match audience {
            Audience::Person => "you",
            Audience::Agent => "the user",
        },
        AcceptedBy::Tool => "the tool's defaults",
        AcceptedBy::Auto => "the agent (mode auto)",
        AcceptedBy::Skip => "the agent (mode skip)",
    }
}

fn short_digest(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("sha256:") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + "sha256:".len()..];
        let hex_len = after.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
        if hex_len == 64 {
            out.push_str(&after[..12]);
            out.push('…');
            rest = &after[hex_len..];
        } else {
            out.push_str("sha256:");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn plain_text(text: &str, verbose: bool) -> String {
    let safe = printable(text);
    if verbose {
        return safe.into_owned();
    }
    let shortened = short_digest(&safe);
    shortened
        .replace("set-contract", "rules change")
        .replace("set-policy", "check policy")
        .replace("remove-inputs", "remove inputs")
        .replace("re-record", "new recording")
        .replace("excluded", "ignored")
        .replace("$bytes", "bytes")
        .replace("points", "outputs")
        .replace("visible arm", "visible inputs")
        .replace("sealed arm", "secret inputs")
        .replace("hidden arm", "hidden inputs")
}

fn write_to_the_second(out: &mut impl Write, at: &str) -> io::Result<()> {
    match at.split_once('.') {
        Some((seconds, _)) => write!(out, "{seconds}Z"),
        None => write!(out, "{at}"),
    }
}

fn notable_user_decision(entry: &AcceptedProposal) -> bool {
    entry.accepted_by == AcceptedBy::User
        && match entry.action {
            Action::RemoveInputs | Action::ReRecord => true,
            Action::SetPolicy => entry
                .changes
                .as_deref()
                .is_some_and(|changes| changes.iter().any(|line| line.starts_with("weakened:"))),
            Action::SetContract => false,
        }
}

fn write_decisions(
    out: &mut impl Write,
    unit: &str,
    decisions: &Decisions,
    verbose: bool,
) -> io::Result<()> {
    writeln!(out, "Decisions for {unit}:")?;
    if let Some(reason) = decisions.recovered {
        writeln!(
            out,
            "  the trusted history starts with a recovery: {}",
            reason.description()
        )?;
    }
    write!(out, "  decision mode: {}", mode_name(decisions.mode))?;
    for (index, change) in decisions.mode_changes.iter().enumerate() {
        let lead = if index == 0 { " (set:" } else { "," };
        write!(out, "{lead} {} at ", mode_name(change.mode))?;
        write_to_the_second(out, &change.at)?;
    }
    if !decisions.mode_changes.is_empty() {
        write!(out, ")")?;
    }
    writeln!(out)?;

    let mut unseen = decisions
        .accepted
        .iter()
        .filter_map(|entry| Some((entry, entry.accepted_by.mode()?)))
        .peekable();
    if unseen.peek().is_some() {
        writeln!(out, "  accepted without the user:")?;
        for (entry, mode) in unseen {
            writeln!(
                out,
                "    {} {} under {}: {}",
                entry.proposal,
                plain_action(entry.action),
                mode_name(mode),
                plain_text(&entry.reason, verbose)
            )?;
            for change in entry.changes.iter().flatten() {
                writeln!(out, "      {}", plain_text(change, verbose))?;
            }
        }
    }

    let mut user_notable = decisions
        .accepted
        .iter()
        .filter(|entry| notable_user_decision(entry))
        .peekable();
    if user_notable.peek().is_some() {
        writeln!(out, "  accepted by the user:")?;
        for entry in user_notable {
            writeln!(
                out,
                "    {} {}: {}",
                entry.proposal,
                plain_action(entry.action),
                plain_text(&entry.reason, verbose)
            )?;
            for change in entry.changes.iter().flatten() {
                writeln!(out, "      {}", plain_text(change, verbose))?;
            }
        }
    }
    Ok(())
}

fn write_waiting_proposals(
    out: &mut impl Write,
    decisions: &Decisions,
    verbose: bool,
) -> io::Result<()> {
    if decisions.undecided.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "Waiting proposals (the person can decide them with `ata decide`):"
    )?;
    for entry in &decisions.undecided {
        let again = entry
            .rejected_before
            .as_ref()
            .map(|rejected| format!(" (rejected {rejected} before in this unit)"))
            .unwrap_or_default();
        writeln!(
            out,
            "  {} {}{again}: {}",
            entry.proposal,
            plain_action(entry.action),
            plain_text(&entry.reason, verbose)
        )?;
        for change in entry.changes.iter().flatten() {
            writeln!(out, "    {}", plain_text(change, verbose))?;
        }
    }
    Ok(())
}

fn verdict_line(unit: &FinalUnitReport, audience: Audience) -> String {
    let gate = &unit.gate;
    let mut line = if gate.event.passed {
        "Passed.".to_owned()
    } else {
        "Failed.".to_owned()
    };
    for (by, count) in gate.decisions.differences.iter().flatten() {
        let (noun, verb) = if *count == 1 {
            ("difference", "was")
        } else {
            ("differences", "were")
        };
        line.push_str(&format!(
            " {count} {noun} {verb} accepted by {}.",
            plain_accepted_by(*by, audience)
        ));
    }
    let unseen = gate
        .decisions
        .accepted
        .iter()
        .filter(|entry| entry.accepted_by.mode().is_some())
        .count();
    match unseen {
        0 => {}
        1 => line.push_str(" 1 proposal took effect without the user."),
        n => line.push_str(&format!(" {n} proposals took effect without the user.")),
    }
    if unit.hidden_not_counted {
        line.push_str(" Hidden results are not counted here.");
    }
    line
}

fn count_label(total: u64, visible: u64, sealed: u64) -> String {
    if visible > 0 && sealed > 0 {
        format!("{total} ({visible} visible, {sealed} secret)")
    } else if sealed > 0 {
        format!("{total} (secret)")
    } else {
        total.to_string()
    }
}

/// A location in plain words, or a selector path, which must stay as it is.
fn plain_place(location: &str, verbose: bool) -> String {
    if location.contains(":$") {
        printable(location).into_owned()
    } else {
        plain_text(location, verbose)
    }
}

fn write_checked_by_type(
    out: &mut impl Write,
    fields: &[TypeOnlyField],
    verbose: bool,
) -> io::Result<()> {
    // Rules of single scenarios can share a path.
    let mut paths: Vec<&str> = fields.iter().map(|field| field.path.as_str()).collect();
    paths.dedup();
    if paths.is_empty() {
        return Ok(());
    }
    let shown = if verbose {
        paths.len()
    } else {
        paths.len().min(MAX_TYPE_ONLY_PATHS)
    };
    write!(out, "Checked by type only, not by value: ")?;
    for (index, path) in paths[..shown].iter().enumerate() {
        if index > 0 {
            write!(out, ", ")?;
        }
        write!(out, "{}", printable(path))?;
    }
    if shown < paths.len() {
        write!(out, " and {} more", paths.len() - shown)?;
    }
    writeln!(out)
}

fn write_example(out: &mut impl Write, example: &DiffExample, verbose: bool) -> io::Result<()> {
    if verbose {
        writeln!(out, "      path: {}", printable(&example.path))?;
    }
    if let Some(expected) = &example.expected {
        writeln!(out, "      expected: {}", printable(&expected.text))?;
        if verbose && expected.raw != expected.text {
            writeln!(out, "      expected (raw): {}", printable(&expected.raw))?;
        }
    }
    if let Some(actual) = &example.actual {
        writeln!(out, "      actual: {}", printable(&actual.text))?;
        if verbose && actual.raw != actual.text {
            writeln!(out, "      actual (raw): {}", printable(&actual.raw))?;
        }
    }
    Ok(())
}

fn write_differences(
    out: &mut impl Write,
    unit: &str,
    groups: &[DifferenceGroup],
    verbose: bool,
) -> io::Result<()> {
    if groups.is_empty() {
        return Ok(());
    }
    writeln!(out, "Differences:")?;
    for group in groups {
        let counts = count_label(group.count, group.visible_count, group.sealed_count);
        match &group.cause {
            DifferenceCause::CrashStderr => {
                writeln!(out, "  stderr differed on {counts} crashing runs")?;
                writeln!(
                    out,
                    "    If that is meant, propose it yourself, without asking, and go on; only the decision is the person's: ata propose {unit} --ignore-stderr --reason \"...\""
                )?;
            }
            DifferenceCause::WaitingDecision { proposal, location } => {
                writeln!(
                    out,
                    "  {}: waiting for decision on {proposal} ({counts})",
                    plain_place(location, verbose)
                )?;
            }
            DifferenceCause::Mismatch { location, kind } => {
                writeln!(
                    out,
                    "  {}: {} ({counts})",
                    plain_place(location, verbose),
                    plain_text(kind, verbose)
                )?;
            }
            DifferenceCause::Incomplete { reason } => {
                writeln!(out, "  {} ({counts})", plain_text(reason, verbose))?;
            }
        }
        if let Some(example) = &group.example {
            write_example(out, example, verbose)?;
        }
    }
    Ok(())
}

fn write_accepted_differences(
    out: &mut impl Write,
    groups: &[AcceptedGroup],
    audience: Audience,
    verbose: bool,
) -> io::Result<()> {
    if groups.is_empty() {
        return Ok(());
    }
    writeln!(out, "Accepted differences:")?;
    for group in groups {
        let counts = count_label(group.count, group.visible_count, group.sealed_count);
        let who = plain_accepted_by(group.accepted_by, audience);
        write!(
            out,
            "  {}: {}, accepted by {who} ({counts})",
            plain_place(&group.location, verbose),
            plain_text(&group.category, verbose),
        )?;
        if verbose && let Some(rule_id) = &group.rule_id {
            write!(out, " [rule {}]", printable(rule_id))?;
        }
        writeln!(out)?;
        if let Some(example) = &group.example {
            write_example(out, example, verbose)?;
        }
    }
    Ok(())
}

fn write_failure_reasons(
    out: &mut impl Write,
    unit: &FinalUnitReport,
    verbose: bool,
) -> io::Result<()> {
    let reasons: Vec<&str> = unit
        .gate
        .event
        .reasons
        .iter()
        .map(String::as_str)
        .filter(|reason| {
            unit.differences.is_empty()
                || (*reason != "mismatches outside the approved contract"
                    && *reason != "visible comparison has mismatches outside the approved contract")
        })
        .collect();
    if reasons.is_empty() {
        return Ok(());
    }
    writeln!(out, "Why it failed:")?;
    for reason in reasons {
        writeln!(out, "  {}", plain_text(reason, verbose))?;
    }
    Ok(())
}

fn write_match_count(out: &mut impl Write, unit: &FinalUnitReport) -> io::Result<()> {
    let gate = &unit.gate;
    if gate.outputs_not_run > 0 {
        writeln!(
            out,
            "outputs match: {}/{} ({} not run)",
            gate.outputs_matched, gate.outputs_total, gate.outputs_not_run
        )
    } else {
        writeln!(
            out,
            "outputs match: {}/{}",
            gate.outputs_matched, gate.outputs_total
        )
    }
}

fn write_input_origins(out: &mut impl Write, unit: &FinalUnitReport) -> io::Result<()> {
    let origins = &unit.gate.input_origins;
    let mut parts = Vec::new();
    if origins.start > 0 {
        parts.push(format!("{} from start", origins.start));
    }
    if origins.added > 0 {
        parts.push(format!("{} added", origins.added));
    }
    if origins.revealed > 0 {
        parts.push(format!("{} previously revealed", origins.revealed));
    }
    if origins.sealed > 0 {
        parts.push(format!("{} secret", origins.sealed));
    }
    if origins.new_requirement > 0 {
        parts.push(format!("{} new requirement", origins.new_requirement));
    }
    if !parts.is_empty() {
        writeln!(out, "inputs: {}", parts.join(", "))?;
    }
    Ok(())
}

fn write_run_counts(out: &mut impl Write, unit: &FinalUnitReport) -> io::Result<()> {
    let gate = &unit.gate;
    write!(out, "final check runs: {}", gate.runs)?;
    if gate.forced_runs > 0 {
        write!(out, ", {} forced", gate.forced_runs)?;
    }
    writeln!(out)?;
    for ts in &gate.rerun_refused_at {
        write!(out, "  agent asked to force a rerun under ask at ")?;
        write_to_the_second(out, ts)?;
        writeln!(out)?;
    }
    Ok(())
}

fn write_sealed(out: &mut impl Write, sealed: &SealedSummary, verbose: bool) -> io::Result<()> {
    let ran = sealed.batch_size;
    match sealed.status.as_str() {
        "pass" => writeln!(out, "  secret inputs: {ran} ran, all passed")?,
        "fail" => writeln!(out, "  secret inputs: {ran} ran, failed")?,
        "not-run" => writeln!(out, "  secret inputs: not run")?,
        "unavailable" => writeln!(out, "  secret inputs: unavailable")?,
        status => writeln!(out, "  secret inputs: {status}")?,
    }
    for batch in &sealed.batches {
        let origin = match batch.made_from {
            MadeFrom::Start => "start inputs",
            MadeFrom::Added => "added inputs",
            MadeFrom::Generator => "generator",
        };
        write!(out, "    from {origin}: {} ran", batch.count)?;
        if batch.failed > 0 {
            write!(
                out,
                "; {} dropped because the original failed",
                batch.failed
            )?;
        }
        if batch.changing > 0 {
            write!(
                out,
                "; {} dropped because the original changed its answer",
                batch.changing
            )?;
        }
        if batch.exhausted {
            write!(out, "; all possible tried")?;
        }
        writeln!(out)?;
    }
    if let Some(reason) = &sealed.reason {
        writeln!(out, "    {}", plain_text(reason, verbose))?;
    }
    Ok(())
}

fn write_independence(
    out: &mut impl Write,
    unit: &FinalUnitReport,
    verbose: bool,
) -> io::Result<()> {
    let gate = &unit.gate;
    write_checks(out, &gate.independence, gate.tool.snapshotted, "", |text| {
        plain_text(text, verbose)
    })?;
    write_sealed(out, &gate.sealed, verbose)?;
    let isolation = match gate.execution_isolation.method {
        IsolationMethod::TempDir => "isolated copy",
        IsolationMethod::Separate => "separate environment",
        IsolationMethod::None => "none",
    };
    if gate.execution_isolation.original_absent_checked {
        writeln!(
            out,
            "  execution isolation: {isolation} (original absence checked)"
        )?;
    } else {
        writeln!(out, "  execution isolation: {isolation}")?;
    }
    let copy_status = match gate.copy_scan.status.as_str() {
        "pass" => "passed",
        "fail" => "failed",
        "not-run" => "not run",
        "not-applicable" => "not applicable",
        other => other,
    };
    if gate.copy_scan.match_count > 0 || gate.copy_scan.status == "fail" {
        writeln!(
            out,
            "  copy scan: {copy_status} ({} matches)",
            gate.copy_scan.match_count
        )?;
    } else {
        writeln!(out, "  copy scan: {copy_status}")?;
    }
    if !gate.copy_scan.too_small_files.is_empty() {
        writeln!(
            out,
            "    files too small: {}",
            gate.copy_scan.too_small_files.join(", ")
        )?;
    }
    if let Some(reason) = &gate.copy_scan.reason {
        writeln!(out, "    {}", plain_text(reason, verbose))?;
    }
    if !gate.checkers.is_empty() {
        writeln!(out, "  checkers:")?;
        for checker in &gate.checkers {
            writeln!(
                out,
                "    {}: {} passed, {} failed, {} not run",
                plain_text(&checker.kind, verbose),
                checker.passed,
                checker.failed,
                checker.not_run
            )?;
        }
    }
    Ok(())
}

fn write_technical_details(out: &mut impl Write, unit: &FinalUnitReport) -> io::Result<()> {
    let gate = &unit.gate;
    writeln!(out, "Technical details:")?;
    writeln!(out, "  check mode: {}", gate.mode.as_str())?;
    writeln!(
        out,
        "  comparison: {}",
        format_comparison_in_force(
            Some(gate.comparison_in_force),
            gate.event.contract_digest.as_deref(),
            gate.errors_checked_by_kind_only,
        )
    )?;
    let origin = match gate.tool.origin {
        ToolOrigin::Installed => "installed",
        ToolOrigin::Manifest => "manifest",
    };
    if gate.tool.snapshotted {
        let digest = gate.tool.snapshot_digest.as_deref().unwrap_or("unknown");
        if gate.tool.snapshot_replaced {
            writeln!(
                out,
                "  tool: {origin} {} (snapshot {digest}, replaced {} time(s))",
                gate.tool.reference, gate.tool.replacement_count
            )?;
        } else {
            writeln!(
                out,
                "  tool: {origin} {} (snapshot {digest})",
                gate.tool.reference
            )?;
        }
    } else {
        writeln!(
            out,
            "  tool: unpinned ({origin} {}, not snapshotted)",
            gate.tool.reference
        )?;
    }
    writeln!(out, "  inputs digest: {}", gate.event.inputs_digest)?;
    if let Some(baseline) = &gate.event.baseline_digest {
        writeln!(out, "  baseline: {baseline}")?;
    }
    if let Some(contract) = &gate.event.contract_digest {
        writeln!(out, "  contract: {contract}")?;
    }
    if let Some(policy) = &gate.event.policy_digest {
        writeln!(out, "  policy: {policy}")?;
    }
    if let Some(orig_rev) = &gate.event.original_revision {
        writeln!(out, "  original revision: {orig_rev}")?;
    }
    if let Some(target_rev) = &gate.event.target_revision {
        writeln!(out, "  target revision: {target_rev}")?;
    }
    for generator in &unit.generators {
        writeln!(
            out,
            "  generator: {} ({})",
            plain_text(&generator.command, true),
            generator.digest
        )?;
    }
    if let Some(plan) = &gate.event.plan_digest {
        writeln!(out, "  plan: {plan}")?;
    }
    if let Some(obs) = &gate.event.observations_digest {
        writeln!(out, "  observations: {obs}")?;
    }
    if let Some(report) = &gate.event.report_digest {
        writeln!(out, "  report: {report}")?;
    }
    if let Some(revealed) = &gate.event.revealed_digest {
        writeln!(out, "  revealed: {revealed}")?;
    }
    Ok(())
}

fn write_heading(
    out: &mut impl Write,
    unit: &FinalUnitReport,
    audience: Audience,
) -> io::Result<()> {
    let name = &unit.gate.event.unit;
    let verdict = verdict_line(unit, audience);
    if unit.gate.cached {
        writeln!(
            out,
            "Final check for {name}: {verdict} (same as last check — nothing changed)"
        )?;
    } else {
        writeln!(out, "Final check for {name}: {verdict}")?;
    }
    if unit.gate.rerun_refused {
        match audience {
            Audience::Agent => {
                writeln!(
                    out,
                    "--again was refused under decision mode ask; showing the last check result."
                )?;
            }
            Audience::Person => {
                writeln!(
                    out,
                    "A forced rerun was refused under decision mode ask; showing the last check result."
                )?;
            }
        }
    }
    Ok(())
}

fn write_agent_unit(out: &mut impl Write, unit: &FinalUnitReport, verbose: bool) -> io::Result<()> {
    let gate = &unit.gate;
    write_decisions(out, &gate.event.unit, &gate.decisions, verbose)?;
    write_heading(out, unit, Audience::Agent)?;
    match unit.end_state {
        EndState::Done => {
            writeln!(out, "{DONE_LINE}")?;
            writeln!(out, "{}", unit.coverage.short_line)?;
            write_checked_by_type(out, &unit.checked_by_type, verbose)?;
        }
        EndState::WaitingForDecision => {
            writeln!(out, "{WAITING_LINE}")?;
            write_checked_by_type(out, &unit.checked_by_type, verbose)?;
            write_waiting_proposals(out, &gate.decisions, verbose)?;
        }
        EndState::Fix => {
            write_match_count(out, unit)?;
            write_checked_by_type(out, &unit.checked_by_type, verbose)?;
            write_differences(out, &gate.event.unit, &unit.differences, verbose)?;
            write_failure_reasons(out, unit, verbose)?;
            write_waiting_proposals(out, &gate.decisions, verbose)?;
            if let Some(next) = &unit.next {
                writeln!(out, "Next: {next}")?;
            }
        }
    }
    if verbose {
        write_technical_details(out, unit)?;
    }
    Ok(())
}

fn write_person_unit(
    out: &mut impl Write,
    unit: &FinalUnitReport,
    verbose: bool,
) -> io::Result<()> {
    let gate = &unit.gate;
    write_decisions(out, &gate.event.unit, &gate.decisions, verbose)?;
    write_heading(out, unit, Audience::Person)?;
    match unit.end_state {
        EndState::Done => {
            writeln!(out, "{DONE_LINE}")?;
            writeln!(out, "{}", unit.coverage.short_line)?;
        }
        EndState::WaitingForDecision => {
            writeln!(out, "{WAITING_LINE}")?;
        }
        EndState::Fix => {}
    }

    write_match_count(out, unit)?;
    write_checked_by_type(out, &unit.checked_by_type, verbose)?;
    write_input_origins(out, unit)?;
    write_run_counts(out, unit)?;
    if !unit.pass_env.is_empty() {
        writeln!(
            out,
            "environment variables passed: {}",
            unit.pass_env.join(", ")
        )?;
    }
    if let Some(mb) = unit.memory_mb {
        match mb {
            0 => writeln!(out, "memory limit: off")?,
            mb => writeln!(out, "memory limit: {mb} MiB")?,
        }
    }
    if !unit.fixed_positions.is_empty() {
        let items: Vec<String> = unit
            .fixed_positions
            .iter()
            .map(|item| printable(item).into_owned())
            .collect();
        writeln!(out, "Fixed by caller (not varied): {}", items.join(", "))?;
    }
    if !unit.generators.is_empty() {
        writeln!(out, "generators:")?;
        for generator in &unit.generators {
            writeln!(
                out,
                "  {} ({})",
                plain_text(&generator.command, verbose),
                generator.digest
            )?;
        }
    }
    write_independence(out, unit, verbose)?;
    write_differences(out, &gate.event.unit, &unit.differences, verbose)?;
    if unit.end_state == EndState::Fix {
        write_failure_reasons(out, unit, verbose)?;
    }
    write_accepted_differences(out, &unit.accepted_differences, Audience::Person, verbose)?;
    if !unit.coverage.never_tried.is_empty() {
        writeln!(out, "What was never tried:")?;
        for item in &unit.coverage.never_tried {
            writeln!(out, "  {}", plain_text(item, verbose))?;
        }
    }
    write_waiting_proposals(out, &gate.decisions, verbose)?;
    if unit.end_state == EndState::Fix
        && let Some(next) = &unit.next
    {
        writeln!(out, "Next: {next}")?;
    }
    if verbose {
        write_technical_details(out, unit)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ata_runtime::final_report::{CoverageSummary, DiffExample, ValuePreview};
    use ata_types::{
        api::{ExecutionIsolation, GateResponse, ToolProvenance},
        compare::ComparisonInForce,
        decisions::{DecisionMode, UndecidedProposal},
        independence::{
            CheckerKindSummary, CopyScanSummary, IndependenceCheck, IndependenceCheckName,
            IndependenceFacts, IndependenceStatus, InputOrigins, SealedBatchSummary,
        },
        policy::{DefaultsProvenance, VerificationMode},
        state::{GateEvent, ModeEvent},
    };

    use super::*;

    const DIGEST_1: &str =
        "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const DIGEST_2: &str =
        "sha256:2222222222222222222222222222222222222222222222222222222222222222";

    fn sample_unit(end_state: EndState) -> FinalUnitReport {
        let passed = end_state == EndState::Done;
        FinalUnitReport {
            gate: GateResponse {
                event: GateEvent {
                    unit: "calc".into(),
                    at: "2026-12-27T12:00:00Z".into(),
                    passed,
                    forced: false,
                    inputs_digest: DIGEST_1.into(),
                    baseline_digest: Some(DIGEST_1.into()),
                    contract_digest: Some(DIGEST_2.into()),
                    policy_digest: None,
                    original_revision: Some("rev-old".into()),
                    target_revision: Some("rev-new".into()),
                    plan_digest: None,
                    observations_digest: None,
                    report_digest: None,
                    revealed_digest: None,
                    counts: BTreeMap::new(),
                    reasons: Vec::new(),
                },
                cached: false,
                rerun_refused: false,
                runs: 2,
                forced_runs: 1,
                rerun_refused_at: vec!["2026-12-27T11:55:00.123Z".into()],
                source: "py".into(),
                tool: ToolProvenance {
                    origin: ToolOrigin::Manifest,
                    reference: "ata/ata-manifest.json".into(),
                    snapshotted: true,
                    snapshot_digest: Some(DIGEST_2.into()),
                    snapshot_replaced: false,
                    replacement_count: 0,
                },
                comparison: None,
                sealed_comparison: None,
                comparison_in_force: ComparisonInForce::default(),
                errors_checked_by_kind_only: 0,
                outputs_matched: 8,
                outputs_total: 10,
                outputs_not_run: 0,
                independence: IndependenceFacts::new(
                    IndependenceCheckName::ALL
                        .map(|check| IndependenceCheck {
                            check,
                            status: IndependenceStatus::Pass,
                            reason: "nothing was found".into(),
                            evidence: Vec::new(),
                        })
                        .into(),
                ),
                sealed: SealedSummary {
                    status: "pass".into(),
                    batch_size: 10,
                    batches: vec![SealedBatchSummary {
                        made_from: MadeFrom::Start,
                        count: 10,
                        failed: 1,
                        changing: 2,
                        exhausted: false,
                    }],
                    reason: None,
                },
                execution_isolation: ExecutionIsolation {
                    method: IsolationMethod::TempDir,
                    original_absent_checked: true,
                },
                copy_scan: CopyScanSummary {
                    status: "pass".into(),
                    too_small_files: vec!["tiny.py".into()],
                    reason: None,
                    match_count: 0,
                },
                checkers: vec![CheckerKindSummary {
                    kind: "lint".into(),
                    passed: 1,
                    failed: 0,
                    not_run: 0,
                }],
                arms: Vec::new(),
                input_origins: InputOrigins {
                    start: 5,
                    added: 2,
                    revealed: 3,
                    sealed: 10,
                    new_requirement: 1,
                },
                mode: VerificationMode::Default,
                defaults: DefaultsProvenance::default(),
                decisions: Decisions {
                    mode: DecisionMode::Ask,
                    mode_changes: vec![ModeEvent {
                        mode: DecisionMode::Ask,
                        at: "2026-12-27T10:00:00.500Z".into(),
                    }],
                    recovered: None,
                    accepted: vec![AcceptedProposal {
                        proposal: "p-1".into(),
                        action: Action::SetContract,
                        accepted_by: AcceptedBy::Auto,
                        at: "2026-12-27T10:05:00Z".into(),
                        reason: "ignore stderr".into(),
                        changes: Some(vec![format!("excluded rule for {DIGEST_1}")]),
                    }],
                    undecided: Vec::new(),
                    differences: Some(BTreeMap::from([(AcceptedBy::Auto, 3)])),
                },
                hidden_differences: None,
            },
            end_state,
            next: (end_state == EndState::Fix)
                .then(|| "fix the target, then run ata --final calc".into()),
            pass_env: vec!["LANG".into(), "TZ".into()],
            memory_mb: None,
            differences: Vec::new(),
            accepted_differences: vec![AcceptedGroup {
                location: "stderr".into(),
                category: "ignored".into(),
                rule_id: Some("rule-ignore-stderr".into()),
                accepted_by: AcceptedBy::User,
                count: 3,
                visible_count: 2,
                sealed_count: 1,
                example: Some(DiffExample {
                    location: "stderr".into(),
                    path: "end:$.stderr".into(),
                    kind: "different value".into(),
                    expected: Some(ValuePreview {
                        text: "Traceback old".into(),
                        raw: r#"{"$bytes":"VHJhY2ViYWNrIG9sZA=="}"#.into(),
                    }),
                    actual: Some(ValuePreview {
                        text: "4 bytes (binary)".into(),
                        raw: r#"{"$bytes":"//4BAg=="}"#.into(),
                    }),
                }),
            }],
            checked_by_type: Vec::new(),
            suggest_ignore_stderr: false,
            coverage: CoverageSummary {
                checked_inputs: 21,
                short_line: "Checked 21 inputs (no stdin).".into(),
                never_tried: vec!["no input sent data on stdin".into()],
            },
            fixed_positions: Vec::new(),
            generators: Vec::new(),
            hidden_not_counted: false,
        }
    }

    fn render(report: &FinalReport, audience: Audience, verbose: bool) -> String {
        let mut buf = Vec::new();
        write_final_report(&mut buf, report, audience, verbose).unwrap();
        String::from_utf8(buf).unwrap()
    }

    fn assert_plain_words(text: &str) {
        for banned in [
            "set-contract",
            "excluded",
            "points:",
            "arm ",
            "$bytes",
            "sha256:",
        ] {
            assert!(
                !text.contains(banned),
                "found banned {banned:?} in:\n{text}"
            );
        }
    }

    #[test]
    fn fields_checked_by_type_are_named_for_passing_and_failing_units() {
        for end_state in [EndState::Done, EndState::Fix] {
            let mut unit = sample_unit(end_state);
            unit.checked_by_type = (0..7)
                .map(|n| TypeOnlyField {
                    path: format!("end:$.files{{\"db.json\"}}{{\"points{n}\"}}"),
                    rule_id: format!("r{n}"),
                    count: 1,
                    visible_count: 1,
                    sealed_count: 0,
                })
                .collect();
            let report = FinalReport {
                units: vec![unit],
                end_state,
                tool_use: None,
                not_shared: None,
            };
            for audience in [Audience::Person, Audience::Agent] {
                let short = render(&report, audience, false);
                let line = short
                    .lines()
                    .find(|line| line.starts_with("Checked by type only, not by value: "))
                    .unwrap_or_else(|| panic!("{short}"));
                assert!(line.contains(r#"{"points4"} and 2 more"#), "{line}");
                assert!(!line.contains("points5"), "{line}");
                let long = render(&report, audience, true);
                assert!(long.contains(r#"{"points6"}"#), "{long}");
            }
        }
    }

    #[test]
    fn done_end_state_person_vs_agent_and_plain_words() {
        let report = FinalReport {
            units: vec![sample_unit(EndState::Done)],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };

        let agent = render(&report, Audience::Agent, false);
        assert_plain_words(&agent);
        assert!(agent.contains(DONE_LINE), "{agent}");
        assert!(agent.contains("Checked 21 inputs (no stdin)."), "{agent}");
        assert!(!agent.contains("What was never tried:"), "{agent}");
        assert!(!agent.contains("no input sent data on stdin"), "{agent}");
        assert!(!agent.contains("Next:"), "{agent}");
        assert!(!agent.contains("--again"), "{agent}");
        assert!(agent.contains("rules change under auto"), "{agent}");

        let person = render(&report, Audience::Person, false);
        assert_plain_words(&person);
        assert!(person.contains(DONE_LINE), "{person}");
        assert!(person.contains("Checked 21 inputs (no stdin)."), "{person}");
        assert!(person.contains("What was never tried:"), "{person}");
        assert!(person.contains("no input sent data on stdin"), "{person}");
        assert!(
            person.contains(
                "inputs: 5 from start, 2 added, 3 previously revealed, 10 secret, 1 new requirement"
            ),
            "{person}"
        );
        assert!(person.contains("final check runs: 2, 1 forced"), "{person}");
        assert!(
            person.contains("agent asked to force a rerun under ask at 2026-12-27T11:55:00Z"),
            "{person}"
        );
        assert!(
            person.contains("environment variables passed: LANG, TZ"),
            "{person}"
        );
        assert!(
            person.contains("secret inputs: pass (nothing was found)"),
            "{person}"
        );
        assert!(person.contains(IndependenceFacts::NOT_CHECKED), "{person}");
        assert!(!person.contains("ran independently"), "{person}");
        assert!(person.contains("Accepted differences:"), "{person}");
        assert!(
            person.contains("accepted by you (3 (2 visible, 1 secret))"),
            "{person}"
        );
        assert!(person.contains("Traceback old"), "{person}");
        assert!(person.contains("4 bytes (binary)"), "{person}");
        assert!(!person.contains("rule-ignore-stderr"), "{person}");
        assert!(!person.contains("Next:"), "{person}");
        assert!(!person.contains("--again"), "{person}");
    }

    #[test]
    fn waiting_for_decision_has_no_next_and_lists_proposals() {
        let mut unit = sample_unit(EndState::WaitingForDecision);
        unit.gate.decisions.undecided.push(UndecidedProposal {
            proposal: "p-2".into(),
            action: Action::SetContract,
            reason: "ignore stderr".into(),
            changes: Some(vec!["ignore stderr".into()]),
            rejected_before: None,
        });
        let report = FinalReport {
            units: vec![unit],
            end_state: EndState::WaitingForDecision,
            tool_use: None,
            not_shared: None,
        };

        for audience in [Audience::Person, Audience::Agent] {
            let text = render(&report, audience, false);
            assert_plain_words(&text);
            assert!(text.contains(WAITING_LINE), "{text}");
            assert!(text.contains("ata decide"), "{text}");
            assert!(text.contains("p-2 rules change"), "{text}");
            assert!(!text.contains("Next:"), "{text}");
        }
    }

    #[test]
    fn what_was_accepted_is_named_before_the_verdict_and_what_waits_after_it() {
        let accepted = |proposal: &str, action, reason: &str, change: &str| AcceptedProposal {
            proposal: proposal.into(),
            action,
            accepted_by: AcceptedBy::User,
            at: "2026-12-27T10:00:00Z".into(),
            reason: reason.into(),
            changes: Some(vec![change.into()]),
        };
        let mut unit = sample_unit(EndState::Done);
        unit.gate.decisions.accepted.extend([
            accepted("p-2", Action::RemoveInputs, "drop flaky", "removes 1 input"),
            accepted(
                "p-3",
                Action::SetPolicy,
                "hide less",
                "weakened: hidden_count 2 -> 0",
            ),
            accepted("p-4", Action::ReRecord, "original changed", "new results"),
        ]);
        unit.gate.decisions.undecided.push(UndecidedProposal {
            proposal: "p-5".into(),
            action: Action::SetContract,
            reason: "still waits".into(),
            changes: None,
            rejected_before: None,
        });
        let report = FinalReport {
            units: vec![unit],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let text = render(&report, Audience::Person, false);
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?}:\n{text}"))
        };
        let verdict = at("Final check for calc: Passed. 3 differences were accepted by the agent");
        for before in [
            "decision mode: ask",
            "p-1 rules change under auto",
            "p-2 remove inputs",
            "weakened: hidden_count 2 -> 0",
            "p-4 new recording",
        ] {
            assert!(at(before) < verdict, "{before}:\n{text}");
        }
        assert!(at("p-5 rules change") > verdict, "{text}");
        assert!(
            text.contains("1 proposal took effect without the user."),
            "{text}"
        );
    }

    #[test]
    fn fix_state_shows_crash_stderr_proposal_and_next() {
        let mut unit = sample_unit(EndState::Fix);
        unit.differences.push(DifferenceGroup {
            cause: DifferenceCause::CrashStderr,
            count: 2,
            visible_count: 1,
            sealed_count: 1,
            example: Some(DiffExample {
                location: "stderr".into(),
                path: "end:$.stderr".into(),
                kind: "different value".into(),
                expected: Some(ValuePreview {
                    text: "Traceback".into(),
                    raw: r#"{"$bytes":"VHJhY2ViYWNr"}"#.into(),
                }),
                actual: Some(ValuePreview {
                    text: "Error".into(),
                    raw: r#"{"$bytes":"RXJyb3I="}"#.into(),
                }),
            }),
        });
        unit.suggest_ignore_stderr = true;
        unit.next = Some(
            "ata propose calc --ignore-stderr --reason \"crash stderr differs\", then run ata --final calc".into(),
        );
        let report = FinalReport {
            units: vec![unit],
            end_state: EndState::Fix,
            tool_use: None,
            not_shared: None,
        };

        for audience in [Audience::Person, Audience::Agent] {
            let text = render(&report, audience, false);
            assert_plain_words(&text);
            assert!(
                text.contains("ata propose calc --ignore-stderr --reason"),
                "{text}"
            );
            assert!(text.contains("Next: "), "{text}");
            assert!(text.contains("outputs match: 8/10"), "{text}");
        }
    }

    #[test]
    fn verbose_includes_digests_rule_ids_and_raw_values() {
        let report = FinalReport {
            units: vec![sample_unit(EndState::Done)],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let text = render(&report, Audience::Person, true);
        assert!(text.contains("Technical details:"), "{text}");
        assert!(text.contains(DIGEST_1), "{text}");
        assert!(text.contains(DIGEST_2), "{text}");
        assert!(text.contains("rule-ignore-stderr"), "{text}");
        assert!(
            text.contains(r#"{"$bytes":"VHJhY2ViYWNrIG9sZA=="}"#),
            "{text}"
        );
    }

    #[test]
    fn hidden_not_counted_and_refused_again_shown() {
        let mut unit = sample_unit(EndState::Done);
        unit.hidden_not_counted = true;
        unit.gate.cached = true;
        unit.gate.rerun_refused = true;
        let report = FinalReport {
            units: vec![unit],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let agent = render(&report, Audience::Agent, false);
        assert!(
            agent.contains("Hidden results are not counted here."),
            "{agent}"
        );
        assert!(agent.contains("same as last check"), "{agent}");
        assert!(
            agent.contains("--again was refused under decision mode ask"),
            "{agent}"
        );
    }

    #[test]
    fn non_default_memory_limit_is_rendered_only_when_set() {
        for (memory_mb, expected) in [
            (None, None),
            (Some(0), Some("memory limit: off")),
            (Some(4096), Some("memory limit: 4096 MiB")),
        ] {
            let mut unit = sample_unit(EndState::Done);
            unit.memory_mb = memory_mb;
            let report = FinalReport {
                units: vec![unit],
                end_state: EndState::Done,
                tool_use: None,
                not_shared: None,
            };
            let person = render(&report, Audience::Person, false);
            match expected {
                Some(line) => assert!(person.contains(line), "missing {line:?} in:\n{person}"),
                None => assert!(
                    !person.contains("memory limit:"),
                    "unexpected memory limit line in:\n{person}"
                ),
            }
        }
    }

    #[test]
    fn fixed_positions_are_rendered_only_when_non_empty() {
        let empty = FinalReport {
            units: vec![sample_unit(EndState::Done)],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let person_empty = render(&empty, Audience::Person, false);
        assert!(
            !person_empty.contains("Fixed by caller (not varied):"),
            "unexpected fixed positions line in:\n{person_empty}"
        );

        let mut unit = sample_unit(EndState::Done);
        unit.fixed_positions = vec![
            "args[1]".into(),
            "files[\"rules\x1b.txt\"]".into(),
            "stdin".into(),
        ];
        let with_fixed = FinalReport {
            units: vec![unit],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let person_fixed = render(&with_fixed, Audience::Person, false);
        assert!(
            person_fixed.contains(
                r#"Fixed by caller (not varied): args[1], files["rules\u{1b}.txt"], stdin"#
            ),
            "missing fixed positions line in:\n{person_fixed}"
        );
    }

    #[test]
    fn generators_and_generator_batch_are_rendered() {
        let empty = FinalReport {
            units: vec![sample_unit(EndState::Done)],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let without = render(&empty, Audience::Person, false);
        assert!(!without.contains("generators:"), "{without}");

        let mut unit = sample_unit(EndState::Done);
        unit.generators = vec![ata_runtime::generator::GeneratorIdentity {
            command: "python3 gen.py".into(),
            digest: DIGEST_1.into(),
        }];
        unit.gate.sealed.batches.push(SealedBatchSummary {
            made_from: MadeFrom::Generator,
            count: 30,
            failed: 0,
            changing: 0,
            exhausted: false,
        });
        let with_gen = FinalReport {
            units: vec![unit],
            end_state: EndState::Done,
            tool_use: None,
            not_shared: None,
        };
        let rendered = render(&with_gen, Audience::Person, false);
        assert!(rendered.contains("generators:\n"), "{rendered}");
        assert!(
            rendered.contains(&format!("  python3 gen.py ({DIGEST_1})\n")),
            "{rendered}"
        );
        assert!(
            rendered.contains("    from generator: 30 ran\n"),
            "{rendered}"
        );
    }
}
