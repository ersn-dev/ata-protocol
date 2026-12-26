//! Human-readable and canonical-JSON rendering of kernel responses for the CLI.

use std::{
    borrow::Cow,
    io::{self, Write},
};

use ata_runtime::{SourceDefaults, response};
use ata_types::{
    api::{
        AddInputsResponse, ApiError, CompareResponse, ProposalResponse, ProposeResponse,
        RecordResponse, StatusEntry, ToolOrigin, ToolProvenance, UnitStatus,
    },
    compare::{CompareReport, ComparisonInForce, ComparisonSource},
    confidence::{ConfidenceResponse, IndependenceSummary},
    contract::CompareSettings,
    decisions::{AcceptedBy, AcceptedProposal, DecisionMode, Decisions},
    json::{canonical_json, serde_json::Value},
    policy::{DefaultsProvenance, ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    state::{Action, GateEvent, Proposal},
};

use crate::io_failure;

pub(crate) fn gate_next_hint(event: &GateEvent) -> String {
    if event.passed {
        return "ata confidence".into();
    }
    if event.reasons == ["the report evaluates no behavioral assertion"] {
        return "the approved contract leaves nothing to check for this unit".into();
    }
    let has = |needle: &str| event.reasons.iter().any(|r| r.contains(needle));
    if waits_for_decision(&event.reasons) {
        "ata decide".into()
    } else if has("insufficient unspent sealed") {
        format!("ata seal {}", event.unit)
    } else if has("requires --env separate") {
        format!("ata gate {} --env separate", event.unit)
    } else if has("trusted reproduce event") || has("reproduce event") {
        format!("ata reproduce {}", event.unit)
    } else if has("unauthenticated") || has("authority") {
        "ata recover".into()
    } else if has("stale original revision")
        || has("does not reproduce the baseline")
        || has("no trusted baseline")
        || has("stale baseline")
    {
        format!("ata record {}", event.unit)
    } else if has("policy")
        || has("checker")
        || has("check \"")
        || has("copy_scan")
        || has("copy scan")
    {
        format!(
            "ata propose {} --policy <POLICY_FILE> --reason \"...\"",
            event.unit
        )
    } else {
        format!(
            "fix the target, check with ata compare {}, then re-run ata gate {}",
            event.unit, event.unit
        )
    }
}

pub(crate) fn status_next_hint(units: &[StatusEntry]) -> Option<&'static str> {
    if units.is_empty() {
        return Some("ata record");
    }
    if units.iter().any(|entry| waits_for_decision(&entry.reasons)) {
        return Some("ata decide");
    }
    let mut any_supported = false;
    let mut any_discovered = false;
    let mut any_recorded = false;
    for entry in units {
        match entry.status {
            UnitStatus::NotSupported => {}
            UnitStatus::Discovered => {
                any_supported = true;
                any_discovered = true;
            }
            UnitStatus::Recorded => {
                any_supported = true;
                any_recorded = true;
            }
            UnitStatus::Verified => {
                any_supported = true;
            }
        }
    }
    if !any_supported {
        None
    } else if any_discovered {
        Some("ata record")
    } else if any_recorded {
        Some("ata gate")
    } else {
        Some("ata confidence")
    }
}

/// Whether an undecided contract declares, or may declare, an input a new requirement; neither a
/// recording nor a gate helps before the user decides it.
fn waits_for_decision(reasons: &[String]) -> bool {
    reasons
        .iter()
        .any(|reason| reason.contains("which nobody has decided"))
}

/// What to do after approving a proposal. A removal takes effect with the approval itself.
pub(crate) fn approved_next_hint(proposal: &Proposal) -> String {
    match proposal.action {
        Action::ReRecord => format!("ata record {}", proposal.unit),
        Action::RemoveInputs | Action::SetContract | Action::SetPolicy => {
            format!("ata gate {}", proposal.unit)
        }
    }
}

/// `text` with control and text-direction characters escaped, so that text from a proposal
/// cannot hide or imitate a line.
pub(crate) fn printable(text: &str) -> Cow<'_, str> {
    let hides = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    };
    if !text.contains(hides) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if hides(c) {
            escaped.extend(c.escape_default());
        } else {
            escaped.push(c);
        }
    }
    Cow::Owned(escaped)
}

pub(crate) const fn mode_name(mode: DecisionMode) -> &'static str {
    match mode {
        DecisionMode::Ask => "ask",
        DecisionMode::Auto => "auto",
        DecisionMode::Skip => "skip",
    }
}

/// What a mode covers, in one sentence.
pub(crate) const fn mode_meaning(mode: DecisionMode) -> &'static str {
    match mode {
        DecisionMode::Ask => "Every proposal waits for you.",
        DecisionMode::Auto => {
            "Contract proposals take effect without you; removed inputs, gate policies and new recordings still wait."
        }
        DecisionMode::Skip => {
            "Every proposal takes effect without you, also removed inputs, gate policies and new recordings."
        }
    }
}

const fn action_name(action: Action) -> &'static str {
    match action {
        Action::ReRecord => "re-record",
        Action::RemoveInputs => "remove-inputs",
        Action::SetContract => "set-contract",
        Action::SetPolicy => "set-policy",
    }
}

fn write_listed(
    out: &mut impl Write,
    head: std::fmt::Arguments<'_>,
    reason: &str,
    changes: Option<&[String]>,
) -> io::Result<()> {
    writeln!(out, "    {head}: {}", printable(reason))?;
    for change in changes.into_iter().flatten() {
        writeln!(out, "      {}", printable(change))?;
    }
    Ok(())
}

/// An RFC 3339 UTC time without its fraction of a second.
fn write_to_the_second(out: &mut impl Write, at: &str) -> io::Result<()> {
    match at.split_once('.') {
        Some((seconds, _)) => write!(out, "{seconds}Z"),
        None => write!(out, "{at}"),
    }
}

/// Whether a user-approved proposal removed inputs, replaced a recording, or weakened a policy.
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

/// What a report says before its verdict: recovery, the decision mode, what was accepted
/// without the user, and user-accepted removals, weakened policies, or replaced recordings.
pub(crate) fn write_decisions(
    out: &mut impl Write,
    unit: &str,
    decisions: &Decisions,
) -> io::Result<()> {
    writeln!(out, "Decisions for {unit:?}:")?;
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
            write_listed(
                out,
                format_args!(
                    "{} {} under {}",
                    entry.proposal,
                    action_name(entry.action),
                    mode_name(mode)
                ),
                &entry.reason,
                entry.changes.as_deref(),
            )?;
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
            write_listed(
                out,
                format_args!("{} {}", entry.proposal, action_name(entry.action)),
                &entry.reason,
                entry.changes.as_deref(),
            )?;
        }
    }
    Ok(())
}

/// What a report says after its verdict: proposals that wait without effect.
pub(crate) fn write_undecided(out: &mut impl Write, decisions: &Decisions) -> io::Result<()> {
    if decisions.undecided.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "  waiting, without effect; the user can decide at the end with `ata decide`:"
    )?;
    for entry in &decisions.undecided {
        let action = action_name(entry.action);
        let again = entry
            .rejected_before
            .as_ref()
            .map(|rejected| format!(", it waits because you rejected {rejected} in this unit"))
            .unwrap_or_default();
        write_listed(
            out,
            format_args!("{} {action}{again}", entry.proposal),
            &entry.reason,
            entry.changes.as_deref(),
        )?;
    }
    Ok(())
}

/// The status line of a unit, after its pre-verdict decisions and before waiting proposals. A
/// verdict never hides that a proposal took effect without the user.
pub(crate) fn write_status_line(out: &mut impl Write, entry: &StatusEntry) -> io::Result<()> {
    write_decisions(out, &entry.unit, &entry.decisions)?;
    write!(
        out,
        "{:?} ({}): {}",
        entry.unit,
        entry.source,
        response::unit_status(entry.status)
    )?;
    let unseen = entry.decisions.accepted.iter();
    if entry.status == UnitStatus::Verified
        && unseen
            .into_iter()
            .any(|accepted| accepted.accepted_by.mode().is_some())
    {
        let full = response::verdict(true, &entry.decisions, false);
        let note = full.strip_prefix("Passed. ").unwrap_or(&full);
        write!(out, " — {note}")?;
    }
    writeln!(out)?;
    write_undecided(out, &entry.decisions)
}

fn add_inputs_command(unit: &str) -> String {
    format!("ata add-inputs {unit} --inputs <FILE>")
}

/// `accepted`: the accepted proposals of the units whose recording consumed one.
pub(crate) fn write_record(
    out: &mut impl Write,
    response: &RecordResponse,
    accepted: &[AcceptedProposal],
) -> io::Result<()> {
    writeln!(out, "Recorded {} baselines", response.recorded.len())?;
    for entry in &response.recorded {
        write!(out, "  {:?}: {}", entry.unit, entry.baseline_digest)?;
        match entry.added {
            Some(added) => writeln!(out, " ({added} inputs added)")?,
            None => writeln!(out)?,
        }
        if let Some(proposal) = &entry.proposal
            && let Some(mode) = accepted
                .iter()
                .find(|entry| entry.proposal == *proposal)
                .and_then(|entry| entry.accepted_by.mode())
        {
            writeln!(
                out,
                "    proposal {proposal} took effect under decision mode {}, without the user",
                mode_name(mode)
            )?;
        }
    }
    for unit in &response.unchanged {
        writeln!(out, "  {unit:?}: unchanged")?;
    }
    for unit in &response.without_inputs {
        writeln!(
            out,
            "  {unit:?}: no inputs yet; add some with {} (after `ata recover`, put them in the unit's pool file)",
            add_inputs_command(unit)
        )?;
    }
    for entry in &response.pending {
        writeln!(
            out,
            "  {:?}: not recorded: {}",
            entry.unit,
            entry.reason.escape_debug()
        )?;
        writeln!(
            out,
            "    candidate {} waits as proposal {}",
            entry.candidate_digest, entry.proposal
        )?;
        if let Some(rejected) = &entry.rejected_before {
            writeln!(
                out,
                "    it waits because you rejected {rejected} in this unit"
            )?;
        }
    }
    Ok(())
}

/// `after_recovery`: the first pending candidate replaces no trusted baseline, so there is no
/// original to restore and only the decision helps.
pub(crate) fn record_next_hint(response: &RecordResponse, after_recovery: bool) -> String {
    if let Some(first) = response.pending.first() {
        if after_recovery {
            return format!(
                "go on with other work; at the end the user can decide proposal {} with ata decide",
                first.proposal
            );
        }
        format!(
            "restore the original, then run ata record {} again; if the change is wanted, go on with other work: at the end the user can decide proposal {} with ata decide",
            first.unit, first.proposal
        )
    } else if response.recorded.is_empty()
        && response.unchanged.is_empty()
        && let Some(unit) = response.without_inputs.first()
    {
        add_inputs_command(unit)
    } else {
        "connect your agent via ata-mcp".into()
    }
}

pub(crate) fn write_added_inputs(
    out: &mut impl Write,
    response: &AddInputsResponse,
) -> io::Result<()> {
    for entry in &response.units {
        writeln!(
            out,
            "Added {} inputs to {:?} ({} already known)",
            entry.added, entry.unit, entry.known
        )?;
        writeln!(out, "  baseline: {}", entry.baseline_digest)?;
    }
    Ok(())
}

/// A new proposal, and whether a decision mode already put it into effect.
pub(crate) fn write_proposed(out: &mut impl Write, response: &ProposeResponse) -> io::Result<()> {
    let proposal = &response.proposal;
    show_proposal(out, proposal)?;
    if let Some(mode) = response
        .decision
        .as_ref()
        .and_then(|decision| decision.mode)
    {
        writeln!(
            out,
            "It took effect at once under decision mode {}, without the user.",
            mode_name(mode)
        )?;
        return writeln!(out, "Next: ata gate {}", proposal.unit);
    }
    if let Some(rejected) = &response.rejected_before {
        writeln!(
            out,
            "It waits because you rejected {rejected} in this unit."
        )?;
    }
    writeln!(
        out,
        "It waits and changes nothing until it is approved. No work stops for it."
    )?;
    writeln!(
        out,
        "Next: go on with your work; at the end the user can decide it with ata decide"
    )
}

/// A proposal with its review, as the user reads it before deciding.
pub(crate) fn write_review(out: &mut impl Write, reviewed: &ProposalResponse) -> io::Result<()> {
    show_proposal(out, &reviewed.proposal)?;
    for line in &reviewed.review {
        writeln!(out, "  {}", printable(line))?;
    }
    Ok(())
}

pub(crate) fn write_seal_summary(
    out: &mut impl Write,
    report: &ata_runtime::SealUnitReport,
    target_count: usize,
) -> io::Result<()> {
    let mut note = String::new();
    if report.budget_reached {
        note.push_str(&format!(
            " (budget reached; run 'ata seal {}' to add more)",
            report.response.unit
        ));
    }
    writeln!(
        out,
        "  {:?}: sealed {} fuzzed scenarios (target {}, {} unspent in pool){note}",
        report.response.unit, report.response.added, target_count, report.response.remaining
    )
}

pub(crate) fn describe_settings(settings: CompareSettings) -> String {
    if settings.is_exact() {
        "exact (key_order=true, messages=true, error_native=true)".into()
    } else {
        format!(
            "key_order={}, messages={}, error_native={}",
            settings.key_order, settings.messages, settings.error_native
        )
    }
}

pub(crate) fn format_comparison_in_force(
    comparison_in_force: Option<ComparisonInForce>,
    contract_digest: Option<&str>,
    errors_checked_by_kind_only: u64,
) -> String {
    let base = match comparison_in_force {
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Default,
        }) => format!("default {}", describe_settings(settings)),
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Tool,
        }) => format!("tool combination: {}", describe_settings(settings)),
        Some(ComparisonInForce {
            settings,
            source: ComparisonSource::Contract,
        }) => match contract_digest {
            Some(digest) => format!("unit contract {digest}: {}", describe_settings(settings)),
            None => format!("unit contract: {}", describe_settings(settings)),
        },
        None => match contract_digest {
            Some(digest) => format!("unit contract {digest}"),
            None => format!("default {}", describe_settings(CompareSettings::default())),
        },
    };
    let kind_only =
        comparison_in_force.is_some_and(|c| !c.settings.messages && !c.settings.error_native);
    if errors_checked_by_kind_only > 0 || kind_only {
        let noun = if errors_checked_by_kind_only == 1 {
            "error"
        } else {
            "errors"
        };
        format!("{base}, {errors_checked_by_kind_only} {noun} checked by kind only")
    } else {
        base
    }
}

pub(crate) fn write_policy_defaults(
    out: &mut impl Write,
    prefix: &str,
    policy: &ToolPolicyDefaults,
) -> io::Result<()> {
    if let Some(hidden) = policy.hidden_count {
        writeln!(out, "{prefix}hidden_count: {hidden}")?;
    }
    if let Some(sealed) = policy.sealed {
        let mut parts = Vec::new();
        if let Some(batch) = sealed.batch_size {
            parts.push(format!("batch_size={batch}"));
        }
        if let Some(strict_batch) = sealed.strict_batch_size {
            parts.push(format!("strict_batch_size={strict_batch}"));
        }
        if !parts.is_empty() {
            writeln!(out, "{prefix}sealed: {}", parts.join(", "))?;
        }
    }
    if let Some(cs) = &policy.copy_scan {
        if cs.enabled == Some(false) {
            writeln!(out, "{prefix}copy_scan: disabled (tool default)")?;
        }
        if let Some(ignore) = &cs.ignore
            && !ignore.is_empty()
        {
            writeln!(out, "{prefix}copy_scan.ignore: {}", ignore.join(", "))?;
        }
    }
    Ok(())
}

pub(crate) fn write_init(
    out: &mut impl Write,
    workspace: &str,
    accepted_sources: &[SourceDefaults],
    checkers: &[ToolCheckerSpec],
    snapshot_digest: Option<&str>,
    target: &str,
) -> io::Result<()> {
    writeln!(out, "Initialized migration into {workspace:?}")?;
    match snapshot_digest {
        Some(digest) => writeln!(out, "Tool snapshot: pinned ({digest})")?,
        None => writeln!(
            out,
            "Tool snapshot: unpinned (--no-snapshot); ran independently will be capped at unknown"
        )?,
    }
    for entry in accepted_sources {
        let source = &entry.source;
        match entry.compare {
            Some(settings) => writeln!(
                out,
                "Comparison ({source} -> {target}, tool combination): {}",
                describe_settings(settings)
            )?,
            None => writeln!(
                out,
                "Comparison ({source} -> {target}, default): {}",
                describe_settings(CompareSettings::default())
            )?,
        }
        for rule in &entry.may_differ {
            writeln!(
                out,
                "  may-differ ({source} -> {target}): {} ({})",
                rule.id,
                rule.path.render()
            )?;
        }
        if let Some(policy) = &entry.policy {
            write_policy_defaults(out, &format!("  policy ({source} -> {target}): "), policy)?;
        }
    }
    for checker in checkers {
        let mode_label = if checker.optional {
            "optional (--strict)"
        } else {
            "default"
        };
        writeln!(
            out,
            "Checker: {} (kind={}, {}, {mode_label})",
            checker.name, checker.kind, checker.identity.digest
        )?;
    }
    writeln!(
        out,
        "To override defaults for a unit, submit a contract or policy with `ata propose` and approve it with `ata decide`."
    )?;
    writeln!(out, "Next: ata record")
}

pub(crate) fn write_error_tiers(out: &mut impl Write, report: &CompareReport) -> io::Result<()> {
    let summary = report.error_tier_summary();
    if !summary.has_error_tiers() {
        return Ok(());
    }
    let mut parts = Vec::new();
    if summary.error_kind > 0 {
        parts.push(format!("{} error-kind", summary.error_kind));
    }
    if summary.native > 0 {
        parts.push(format!("{} native", summary.native));
    }
    if summary.message > 0 {
        parts.push(format!("{} message", summary.message));
    }
    if summary.other > 0 {
        parts.push(format!("{} other", summary.other));
    }
    writeln!(out, "  failing points: {}", parts.join(", "))?;
    if summary.only_messages() {
        writeln!(out, "  failed only on error messages")?;
    }
    Ok(())
}

pub(crate) fn write_compare_header(
    out: &mut impl Write,
    response: &CompareResponse,
) -> io::Result<()> {
    writeln!(out, "Target revision {:?}", response.target_revision)?;
    match &response.baseline_digest {
        Some(baseline) => writeln!(out, "Baseline {baseline}")?,
        None => writeln!(out, "No baseline: evaluating contract requirements only")?,
    }
    match &response.contract_digest {
        Some(contract) => writeln!(out, "Contract {contract}")?,
        None => writeln!(out, "No approved contract: every point is preserved")?,
    }
    writeln!(
        out,
        "Comparison: {}",
        format_comparison_in_force(
            Some(response.comparison_in_force),
            response.contract_digest.as_deref(),
            response.errors_checked_by_kind_only,
        )
    )?;
    write_error_tiers(out, &response.comparison)
}

pub(crate) fn format_outputs_match(matched: u64, evaluated: u64, not_run: u64) -> String {
    if not_run > 0 {
        format!("{matched}/{evaluated} ({not_run} not-run)")
    } else {
        format!("{matched}/{evaluated}")
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_gate(
    out: &mut impl Write,
    gate: &GateEvent,
    decisions: &Decisions,
    source: Option<&str>,
    tool: Option<&ToolProvenance>,
    comparison: Option<&CompareReport>,
    comparison_in_force: Option<ComparisonInForce>,
    errors_checked_by_kind_only: u64,
    outputs: Option<(u64, u64, u64)>,
    independence: Option<&IndependenceSummary>,
    mode: Option<VerificationMode>,
    defaults: Option<DefaultsProvenance>,
    show_breakdown: bool,
) -> io::Result<()> {
    let counts: Vec<_> = gate
        .counts
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    writeln!(
        out,
        "Gate for {:?}: {}",
        gate.unit,
        response::verdict(gate.passed, decisions, false)
    )?;
    writeln!(out, "  points: {}", counts.join(", "))?;
    if let Some(mode) = mode {
        writeln!(out, "  check: {}", mode.as_str())?;
    }
    if let Some((matched, evaluated, not_run)) = outputs {
        writeln!(
            out,
            "  outputs match: {}",
            format_outputs_match(matched, evaluated, not_run)
        )?;
    }
    if let Some(ind) = independence {
        writeln!(out, "  ran independently: {}", ind.verdict.as_str())?;
        for item in &ind.evidence {
            writeln!(out, "    {}", item.escape_debug())?;
        }
    }
    if let Some(source) = source {
        writeln!(out, "  source: {source}")?;
    }
    if let Some(tool) = tool {
        let origin = match tool.origin {
            ToolOrigin::Installed => "installed",
            ToolOrigin::Manifest => "manifest",
        };
        if tool.snapshotted {
            let digest = tool.snapshot_digest.as_deref().unwrap_or("unknown");
            if tool.snapshot_replaced {
                writeln!(
                    out,
                    "  tool: {origin} {:?} (snapshot {digest}, replaced {} time(s))",
                    tool.reference, tool.replacement_count
                )?;
            } else {
                writeln!(
                    out,
                    "  tool: {origin} {:?} (snapshot {digest})",
                    tool.reference
                )?;
            }
        } else {
            writeln!(
                out,
                "  tool: unpinned ({origin} {:?}, not snapshotted)",
                tool.reference
            )?;
        }
    }
    if let Some(defaults) = defaults {
        writeln!(
            out,
            "  defaults: contract={}, policy={}, checkers={}",
            defaults.contract.as_str(),
            defaults.policy.as_str(),
            defaults.checkers.as_str()
        )?;
    }
    writeln!(
        out,
        "  comparison: {}",
        format_comparison_in_force(
            comparison_in_force,
            gate.contract_digest.as_deref(),
            errors_checked_by_kind_only,
        )
    )?;
    if let Some(report) = comparison {
        write_error_tiers(out, report)?;
    }
    if show_breakdown {
        if let Some(baseline) = &gate.baseline_digest {
            writeln!(out, "  baseline: {baseline}")?;
        }
        if let Some(contract) = &gate.contract_digest {
            writeln!(out, "  contract: {contract}")?;
        }
        if let Some(policy) = &gate.policy_digest {
            writeln!(out, "  policy: {policy}")?;
        }
        if let Some(orig_rev) = &gate.original_revision {
            writeln!(out, "  original revision: {orig_rev:?}")?;
        }
        if let Some(target_rev) = &gate.target_revision {
            writeln!(out, "  target revision: {target_rev:?}")?;
        }
        if let Some(plan) = &gate.plan_digest {
            writeln!(out, "  plan: {plan}")?;
        }
        if let Some(obs) = &gate.observations_digest {
            writeln!(out, "  observations: {obs}")?;
        }
        if let Some(revealed) = &gate.revealed_digest {
            writeln!(out, "  revealed: {revealed}")?;
        }
    }
    for reason in &gate.reasons {
        writeln!(out, "  {}", reason.escape_debug())?;
    }
    if let Some(report) = &gate.report_digest {
        writeln!(out, "  report {report}")?;
    }
    write_undecided(out, decisions)?;
    Ok(())
}

pub(crate) fn write_confidence(
    out: &mut impl Write,
    response: &ConfidenceResponse,
) -> io::Result<()> {
    if response.units.is_empty() {
        writeln!(out, "No discovered units")?;
        return Ok(());
    }
    for entry in &response.units {
        let decisions = entry
            .components
            .as_ref()
            .and_then(|components| components.decisions.as_ref());
        if let Some(decisions) = decisions {
            write_decisions(out, &entry.unit, decisions)?;
        }
        writeln!(
            out,
            "{:?}: {} ({})",
            entry.unit,
            entry.level.as_str(),
            entry.version
        )?;
        match entry.gate_passed {
            None => {
                writeln!(out, "  no trusted gate recorded")?;
                if let Some(decisions) = decisions {
                    write_undecided(out, decisions)?;
                }
                continue;
            }
            Some(passed) => {
                let verdict = decisions.map_or_else(
                    || if passed { "Passed." } else { "Failed." }.to_owned(),
                    |d| response::verdict(passed, d, false),
                );
                writeln!(out, "  gate: {verdict}")?;
            }
        }
        writeln!(
            out,
            "  outputs match: {}",
            format_outputs_match(
                entry.outputs_matched,
                entry.outputs_total,
                entry.outputs_not_run
            )
        )?;
        writeln!(
            out,
            "  ran independently: {}",
            entry.ran_independently.as_str()
        )?;
        for item in &entry.independence_evidence {
            writeln!(out, "    {}", item.escape_debug())?;
        }
        if let Some(components) = &entry.components {
            if let Some(mode) = components.mode {
                writeln!(out, "  mode: {}", mode.as_str())?;
            }
            if let Some(tool) = &components.tool {
                if !tool.snapshotted {
                    writeln!(out, "  tool: unpinned")?;
                } else if tool.snapshot_replaced {
                    writeln!(
                        out,
                        "  tool: snapshot replaced {} time(s)",
                        tool.replacement_count
                    )?;
                }
            }
            if let Some(defaults) = components.defaults {
                writeln!(
                    out,
                    "  defaults: contract={}, policy={}, checkers={}",
                    defaults.contract.as_str(),
                    defaults.policy.as_str(),
                    defaults.checkers.as_str()
                )?;
            }
            for arm in &components.arms {
                writeln!(
                    out,
                    "  arm {}: {}/{} ({})",
                    arm.kind, arm.matched, arm.total, arm.status
                )?;
            }
            writeln!(
                out,
                "  sealed: {} (batch {}, remaining {})",
                components.sealed.status, components.sealed.batch_size, components.sealed.remaining
            )?;
            if let Some(reason) = &components.sealed.reason {
                writeln!(out, "    {}", reason.escape_debug())?;
            }
            writeln!(
                out,
                "  environment: {} (original_absent_checked={})",
                components.execution_isolation.method.as_str(),
                components.execution_isolation.original_absent_checked
            )?;
            writeln!(
                out,
                "  copy_scan: {} (matches={})",
                components.copy_scan.status, components.copy_scan.match_count
            )?;
            if !components.copy_scan.too_small_files.is_empty() {
                writeln!(
                    out,
                    "    too_small_files: {}",
                    components.copy_scan.too_small_files.join(", ")
                )?;
            }
            if let Some(reason) = &components.copy_scan.reason {
                writeln!(out, "    {}", reason.escape_debug())?;
            }
            for checker in &components.checkers {
                writeln!(
                    out,
                    "  checker {}: {} pass, {} fail, {} not-run",
                    checker.kind, checker.passed, checker.failed, checker.not_run
                )?;
            }
            let source = match components.comparison.source {
                ComparisonSource::Default => "default",
                ComparisonSource::Tool => "tool combination",
                ComparisonSource::Contract => "active contract",
            };
            writeln!(
                out,
                "  comparison: {source} (key_order={}, messages={}, error_native={}, relaxations={}, errors_by_kind_only={})",
                components.comparison.key_order,
                components.comparison.messages,
                components.comparison.error_native,
                components.comparison.has_contract_relaxations,
                components.comparison.errors_checked_by_kind_only
            )?;
            if components.stale {
                writeln!(out, "  staleness: stale")?;
                for reason in &components.stale_reasons {
                    writeln!(out, "    {}", reason.escape_debug())?;
                }
            } else {
                writeln!(out, "  staleness: current")?;
            }
        }
        if let Some(decisions) = decisions {
            write_undecided(out, decisions)?;
        }
    }
    Ok(())
}

pub(crate) struct Output {
    pub(crate) json: bool,
}

impl Output {
    /// Print one answer, as canonical JSON or as text for a person.
    pub(crate) fn emit(
        &self,
        wire: impl FnOnce() -> Value,
        human: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
    ) -> Result<(), ApiError> {
        let mut answer = Vec::new();
        if self.json {
            writeln!(answer, "{}", canonical(wire()))
        } else {
            human(&mut answer)
        }
        .map_err(io_failure)?;
        print(&answer)
    }
}

/// Write a whole answer to stdout. A reader such as `head` that has seen enough is no failure.
pub(crate) fn print(answer: &[u8]) -> Result<(), ApiError> {
    let mut out = io::stdout().lock();
    match out.write_all(answer).and_then(|()| out.flush()) {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written.map_err(io_failure),
    }
}

pub(crate) fn canonical(value: Value) -> String {
    canonical_json(&value).expect("kernel responses contain valid JSON numbers")
}

pub(crate) fn write_comparison(out: &mut impl Write, report: &CompareReport) -> io::Result<()> {
    for point in &report.points {
        for outcome in &point.outcomes {
            let rule = outcome
                .rule_id
                .as_deref()
                .map_or_else(String::new, |id| format!(" [{}]", printable(id)));
            writeln!(
                out,
                "  {} {}: {} {}{rule}",
                point.scenario_id,
                point.point,
                outcome.category.as_str(),
                outcome.status.as_str()
            )?;
            for diff in &outcome.differences {
                writeln!(
                    out,
                    "    {}: {}",
                    diff.path.escape_debug(),
                    diff.kind.as_str()
                )?;
                for (label, detail) in [("expected", &diff.expected), ("actual", &diff.actual)] {
                    if let Some(detail) = detail {
                        writeln!(out, "      {label}: {}", detail.escape_debug())?;
                    }
                }
            }
        }
    }
    for record in &report.unexpected {
        writeln!(
            out,
            "  Unexpected record for {} ({})",
            record.scenario_id.escape_debug(),
            record.kind.as_str()
        )?;
    }
    for (scenario, reason) in &report.failures {
        writeln!(
            out,
            "  Scenario failed: {scenario}: {}",
            reason.escape_debug()
        )?;
    }
    for rule in &report.unapplied {
        writeln!(out, "  Unapplied rule: {rule}")?;
    }
    for warning in &report.warnings {
        writeln!(out, "  Warning: {}", warning.escape_debug())?;
    }
    Ok(())
}

pub(crate) fn show_proposal(out: &mut impl Write, proposal: &Proposal) -> io::Result<()> {
    writeln!(
        out,
        "Proposal {}: {} for {:?}",
        proposal.id,
        action_name(proposal.action),
        proposal.unit
    )?;
    writeln!(out, "  proposed: {}", proposal.at)?;
    if let Some(candidate) = &proposal.candidate_digest {
        writeln!(out, "  candidate baseline: {candidate}")?;
    }
    if let Some(replaces) = &proposal.replaces {
        match replaces {
            Some(seq) => writeln!(out, "  replaces record event {seq}")?,
            None => writeln!(out, "  replaces no trusted record")?,
        }
    }
    for id in proposal.scenario_ids.iter().flatten() {
        writeln!(out, "  removes input: {}", printable(id))?;
    }
    if let Some(root) = proposal.root {
        writeln!(out, "  baseline root: record event {root}")?;
    }
    if let Some(contract) = &proposal.contract_digest {
        writeln!(out, "  contract: {contract}")?;
    }
    if let Some(prior) = &proposal.prior_contract_digest {
        writeln!(
            out,
            "  prior contract: {}",
            prior.as_deref().unwrap_or("none")
        )?;
    }
    if let Some(policy) = &proposal.policy_digest {
        writeln!(out, "  policy: {policy}")?;
    }
    if let Some(prior) = &proposal.prior_policy_digest {
        writeln!(
            out,
            "  prior policy: {}",
            prior.as_deref().unwrap_or("none")
        )?;
    }
    writeln!(out, "  reason: {:?}", proposal.reason)
}

pub(crate) fn write_context(out: &mut impl Write, envelope: &Value) -> io::Result<()> {
    let unit = envelope["unit"].as_str().unwrap_or("?");
    let source = envelope["source"].as_str().unwrap_or("?");
    let tool = envelope["tool"].as_str().unwrap_or("?");
    let target = envelope["target"].as_str().unwrap_or("?");
    let status = envelope["status"].as_str().unwrap_or("?");
    writeln!(
        out,
        "Context for {unit:?} ({source} -> {target}, tool {tool:?})"
    )?;
    writeln!(out, "  status: {status}")?;
    if let Some(items) = envelope["items"].as_array() {
        writeln!(out, "  items: {}", items.len())?;
        for item in items {
            let severity = item["severity"].as_str().unwrap_or("info");
            let category = item["category"].as_str().unwrap_or("note");
            let message = item["message"].as_str().unwrap_or("");
            writeln!(
                out,
                "    [{severity}] {category}: {}",
                message.escape_debug()
            )?;
        }
    }
    if let Some(notes) = envelope["text"].as_array()
        && !notes.is_empty()
    {
        writeln!(out, "  notes: {}", notes.len())?;
        for note in notes {
            if let Some(text) = note.as_str() {
                writeln!(out, "    {}", text.escape_debug())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ata_types::{
        api::{AddedInputs, CompareResponse, PendingUnit, RecordedUnit},
        compare::{
            CompareReport, ComparisonInForce, ComparisonSource, Diff, DiffKind, Outcome,
            PointReport, Status,
        },
        contract::{Category, CompareSettings},
        state::{Decision, GateEvent},
    };

    use super::*;

    fn sample_gate(passed: bool, contract_digest: Option<&str>) -> GateEvent {
        GateEvent {
            unit: "calc".into(),
            at: "2026-12-15T00:00:00Z".into(),
            passed,
            inputs_digest:
                "sha256:0000000000000000000000000000000000000000000000000000000000000001".into(),
            baseline_digest: Some(
                "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
            ),
            contract_digest: contract_digest.map(str::to_owned),
            policy_digest: None,
            original_revision: Some("r1".into()),
            target_revision: Some("t1".into()),
            plan_digest: None,
            observations_digest: None,
            report_digest: None,
            revealed_digest: None,
            counts: BTreeMap::from([("mismatch".into(), 1)]),
            reasons: Vec::new(),
        }
    }

    fn report_with_diffs(diffs: Vec<Vec<Diff>>) -> CompareReport {
        CompareReport {
            arm_kind: "visible".into(),
            points: diffs
                .into_iter()
                .enumerate()
                .map(|(i, differences)| PointReport {
                    scenario_id: format!("sha256:{i:064x}"),
                    point: "after-call".into(),
                    outcomes: vec![Outcome {
                        category: Category::Preserve,
                        rule_id: None,
                        path: None,
                        status: if differences.is_empty() {
                            Status::Match
                        } else {
                            Status::Mismatch
                        },
                        expectation: None,
                        differences,
                        accepted_by: None,
                    }],
                    baseline_kind: None,
                    baseline: None,
                    target: None,
                })
                .collect(),
            unexpected: Vec::new(),
            failures: Vec::new(),
            unapplied: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn init_output_describes_default_and_tool_comparison() {
        let mut buf = Vec::new();
        write_init(
            &mut buf,
            "migrated",
            &[SourceDefaults {
                source: "python".into(),
                compare: None,
                may_differ: Vec::new(),
                policy: None,
            }],
            &[],
            Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            "rust",
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(
            text.contains("Initialized migration into \"migrated\""),
            "{text}"
        );
        assert!(text.contains("Tool snapshot: pinned"), "{text}");
        assert!(text.contains("python -> rust, default"), "{text}");
        assert!(text.contains("exact"), "{text}");
        assert!(text.contains("ata propose"), "{text}");
        assert!(text.contains("ata decide"), "{text}");

        let mut buf = Vec::new();
        write_init(
            &mut buf,
            "migrated",
            &[SourceDefaults {
                source: "python".into(),
                compare: Some(CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                }),
                may_differ: Vec::new(),
                policy: None,
            }],
            &[],
            None,
            "rust",
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("Tool snapshot: unpinned"), "{text}");
        assert!(text.contains("python -> rust, tool combination"), "{text}");
        assert!(
            text.contains("key_order=true, messages=false, error_native=false"),
            "{text}"
        );
    }

    #[test]
    fn gate_output_reports_comparison_source_kind_only_and_error_tiers() {
        let only_msg_report = report_with_diffs(vec![vec![Diff {
            path: "after-call:$.result.error.message".into(),
            kind: DiffKind::Message,
            expected: Some("\"old\"".into()),
            actual: Some("\"new\"".into()),
        }]]);
        let mut buf = Vec::new();
        write_gate(
            &mut buf,
            &sample_gate(false, None),
            &Decisions::default(),
            None,
            None,
            Some(&only_msg_report),
            Some(ComparisonInForce::default()),
            0,
            None,
            None,
            Some(VerificationMode::Default),
            Some(DefaultsProvenance::default()),
            false,
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("check: default"), "{text}");
        assert!(text.contains("comparison: default exact"), "{text}");
        assert!(text.contains("failing points: 1 message"), "{text}");
        assert!(text.contains("failed only on error messages"), "{text}");

        let mixed_report = report_with_diffs(vec![
            vec![
                Diff {
                    path: "after-call:$.result.error.kind".into(),
                    kind: DiffKind::ErrorKind,
                    expected: Some("\"value\"".into()),
                    actual: Some("\"type\"".into()),
                },
                Diff {
                    path: "after-call:$.result.error.native".into(),
                    kind: DiffKind::ErrorKind,
                    expected: Some("\"ValueError\"".into()),
                    actual: Some("\"TypeError\"".into()),
                },
            ],
            vec![Diff {
                path: "after-call:$.result.error.message".into(),
                kind: DiffKind::Message,
                expected: Some("\"a\"".into()),
                actual: Some("\"b\"".into()),
            }],
        ]);
        let digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut buf = Vec::new();
        write_gate(
            &mut buf,
            &sample_gate(false, Some(digest)),
            &Decisions::default(),
            None,
            None,
            Some(&mixed_report),
            Some(ComparisonInForce {
                settings: CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                },
                source: ComparisonSource::Contract,
            }),
            2,
            None,
            None,
            Some(VerificationMode::Strict),
            None,
            true,
        )
        .unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("check: strict"), "{text}");
        assert!(
            text.contains(&format!(
                "comparison: unit contract {digest}: key_order=true, messages=false, error_native=false, 2 errors checked by kind only"
            )),
            "{text}"
        );
        assert!(
            text.contains("failing points: 1 error-kind, 1 native, 1 message"),
            "{text}"
        );
        assert!(!text.contains("failed only on error messages"), "{text}");

        // When not-run > 0 (e.g. driver timeout or early invocation failure), not-run points
        // are separated from the denominator and labeled explicitly in both gate and confidence.
        let mut gate_buf = Vec::new();
        write_gate(
            &mut gate_buf,
            &sample_gate(false, None),
            &Decisions::default(),
            None,
            None,
            None,
            Some(ComparisonInForce::default()),
            0,
            Some((0, 0, 1053)),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let gate_text = String::from_utf8(gate_buf).unwrap();
        assert!(
            gate_text.contains("outputs match: 0/0 (1053 not-run)"),
            "{gate_text}"
        );

        let mut conf_buf = Vec::new();
        let conf = ConfidenceResponse {
            units: vec![ata_types::confidence::ConfidenceSummary {
                version: ata_types::confidence::CONFIDENCE_VERSION.into(),
                unit: "u".into(),
                level: ata_types::confidence::ConfidenceLevel::None,
                gate_passed: Some(false),
                outputs_matched: 2,
                outputs_total: 3,
                outputs_not_run: 4,
                ran_independently: ata_types::confidence::IndependenceVerdict::Unknown,
                independence_evidence: Vec::new(),
                components: None,
            }],
        };
        write_confidence(&mut conf_buf, &conf).unwrap();
        let conf_text = String::from_utf8(conf_buf).unwrap();
        assert!(
            conf_text.contains("outputs match: 2/3 (4 not-run)"),
            "{conf_text}"
        );
    }

    #[test]
    fn compare_output_reports_tool_source_kind_only_and_error_tiers() {
        let report = report_with_diffs(vec![vec![Diff {
            path: "after-call:$.result.error.message".into(),
            kind: DiffKind::Message,
            expected: Some("\"old\"".into()),
            actual: Some("\"new\"".into()),
        }]]);
        let response = CompareResponse {
            target_revision: "t1".into(),
            baseline_digest: Some(
                "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
            ),
            contract_digest: None,
            comparison: report,
            comparison_in_force: ComparisonInForce {
                settings: CompareSettings {
                    key_order: true,
                    messages: false,
                    error_native: false,
                },
                source: ComparisonSource::Tool,
            },
            errors_checked_by_kind_only: 1,
        };
        let mut buf = Vec::new();
        write_compare_header(&mut buf, &response).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(
            text.contains(
                "Comparison: tool combination: key_order=true, messages=false, error_native=false, 1 error checked by kind only"
            ),
            "{text}"
        );
        assert!(text.contains("failing points: 1 message"), "{text}");
        assert!(text.contains("failed only on error messages"), "{text}");
    }

    #[test]
    fn gate_next_hint_covers_pass_human_blocks_and_code_mismatch() {
        assert_eq!(gate_next_hint(&sample_gate(true, None)), "ata confidence");

        let with_reason = |reason: &str| {
            let mut gate = sample_gate(false, None);
            gate.reasons = vec![reason.into()];
            gate_next_hint(&gate)
        };
        assert_eq!(
            with_reason("insufficient unspent sealed scenarios"),
            "ata seal calc"
        );
        assert_eq!(
            with_reason("gate policy requires --env separate"),
            "ata gate calc --env separate"
        );
        assert_eq!(
            with_reason(
                "separate gate requires a trusted reproduce event matching the current baseline and original revision"
            ),
            "ata reproduce calc"
        );
        assert_eq!(
            with_reason("historical baseline is unauthenticated; restore or adopt it instead"),
            "ata recover"
        );
        assert_eq!(with_reason("stale original revision"), "ata record calc");
        assert_eq!(
            with_reason("check \"lint\" failed"),
            "ata propose calc --policy <POLICY_FILE> --reason \"...\""
        );
        assert_eq!(
            with_reason("mismatches outside the approved contract"),
            "fix the target, check with ata compare calc, then re-run ata gate calc"
        );
    }

    fn text(write: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> String {
        let mut out = Vec::new();
        write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn record_output_says_how_to_settle_each_unit() {
        let mut response = RecordResponse {
            recorded: vec![RecordedUnit {
                unit: "grown".into(),
                baseline_digest: "sha256:new".into(),
                added: Some(2),
                proposal: None,
            }],
            pending: vec![PendingUnit {
                rejected_before: None,
                unit: "changed".into(),
                proposal: "p-1".into(),
                candidate_digest: "sha256:candidate".into(),
                reason: "the original revision changed".into(),
            }],
            unchanged: vec!["same".into()],
            without_inputs: vec!["empty".into()],
        };
        let shown = text(|out| write_record(out, &response, &[]));
        for line in [
            "Recorded 1 baselines\n",
            "  \"grown\": sha256:new (2 inputs added)\n",
            "  \"same\": unchanged\n",
            "  \"empty\": no inputs yet; add some with ata add-inputs empty --inputs <FILE> (after",
            "  \"changed\": not recorded: the original revision changed\n",
        ] {
            assert!(shown.contains(line), "{shown}");
        }

        // Neither hint tells the reader to stop for the decision.
        for after_recovery in [false, true] {
            let next = record_next_hint(&response, after_recovery);
            assert_eq!(next.starts_with("restore the original"), !after_recovery);
            assert!(
                next.contains("at the end the user can decide proposal p-1"),
                "{next}"
            );
        }

        response.pending.clear();
        assert_eq!(
            record_next_hint(&response, false),
            "connect your agent via ata-mcp"
        );
        response.recorded.clear();
        response.unchanged.clear();
        assert_eq!(
            record_next_hint(&response, false),
            "ata add-inputs empty --inputs <FILE>"
        );
    }

    #[test]
    fn input_commands_show_counts_and_the_removal_under_review() {
        let added = AddInputsResponse {
            units: vec![AddedInputs {
                unit: "calc".into(),
                baseline_digest: "sha256:new".into(),
                added: 2,
                known: 1,
            }],
        };
        assert_eq!(
            text(|out| write_added_inputs(out, &added)),
            "Added 2 inputs to \"calc\" (1 already known)\n  baseline: sha256:new\n"
        );

        let removal = Proposal {
            id: "p-4".into(),
            at: "2026-12-25T00:00:00Z".into(),
            unit: "calc".into(),
            action: Action::RemoveInputs,
            candidate_digest: None,
            replaces: None,
            scenario_ids: Some(vec!["sha256:a".into(), "sha256:b".into()]),
            root: Some(3),
            contract_digest: None,
            prior_contract_digest: None,
            policy_digest: None,
            prior_policy_digest: None,
            reason: "wrong inputs".into(),
        };
        let mut response = ProposeResponse {
            rejected_before: None,
            proposal: removal,
            decision: None,
        };
        let shown = text(|out| write_proposed(out, &response));
        for part in [
            "Proposal p-4: remove-inputs for \"calc\"\n",
            "  removes input: sha256:a\n  removes input: sha256:b\n",
            "  reason: \"wrong inputs\"\n",
            "at the end the user can decide it with ata decide\n",
        ] {
            assert!(shown.contains(part), "{shown}");
        }
        assert_eq!(approved_next_hint(&response.proposal), "ata gate calc");

        response.decision = Some(Decision {
            proposal: "p-4".into(),
            proposal_digest: response.proposal.digest(),
            at: "2026-12-25T00:00:00Z".into(),
            mode: Some(DecisionMode::Skip),
        });
        let shown = text(|out| write_proposed(out, &response));
        assert!(
            shown.contains("took effect at once under decision mode skip"),
            "{shown}"
        );
        assert!(!shown.contains("ata decide"), "{shown}");
    }

    #[test]
    fn a_contract_that_leaves_nothing_to_check_does_not_blame_the_target() {
        let mut gate = sample_gate(false, None);
        gate.reasons = vec!["the report evaluates no behavioral assertion".into()];
        let hint = gate_next_hint(&gate);
        assert!(hint.contains("leaves nothing to check"), "{hint}");
        gate.reasons
            .push("mismatches outside the approved contract".into());
        assert!(gate_next_hint(&gate).starts_with("fix the target"));
    }

    #[test]
    fn status_next_hint_follows_unit_progress() {
        assert_eq!(status_next_hint(&[]), Some("ata record"));

        let entry = |status| StatusEntry {
            unit: "u".into(),
            source: "original".into(),
            status,
            reasons: Vec::new(),
            unauthenticated_decisions: Vec::new(),
            contract_digest: None,
            policy_digest: None,
            decisions: Default::default(),
        };
        assert_eq!(status_next_hint(&[entry(UnitStatus::NotSupported)]), None);
        assert_eq!(
            status_next_hint(&[entry(UnitStatus::Discovered), entry(UnitStatus::Verified)]),
            Some("ata record")
        );
        assert_eq!(
            status_next_hint(&[entry(UnitStatus::Recorded), entry(UnitStatus::Verified)]),
            Some("ata gate")
        );
        assert_eq!(
            status_next_hint(&[entry(UnitStatus::Verified), entry(UnitStatus::NotSupported)]),
            Some("ata confidence")
        );
    }

    #[test]
    fn human_reports_name_mode_honest_verdict_user_weakenings_and_order_undecided_after_verdict() {
        use ata_types::{
            api::ExecutionIsolation,
            confidence::{
                ComparisonSummary, ConfidenceComponents, ConfidenceLevel, ConfidenceSummary,
                CopyScanSummary, IndependenceVerdict, SealedSummary,
            },
            decisions::{AcceptedBy, UndecidedProposal},
        };

        // 1. Clean default Decisions still names `decision mode: ask` in status.
        let clean_entry = StatusEntry {
            unit: "calc".into(),
            source: "python".into(),
            status: UnitStatus::Recorded,
            reasons: Vec::new(),
            unauthenticated_decisions: Vec::new(),
            contract_digest: None,
            policy_digest: None,
            decisions: Decisions::default(),
        };
        let status_clean = text(|out| write_status_line(out, &clean_entry));
        assert!(
            status_clean.contains("decision mode: ask"),
            "{status_clean}"
        );

        // 2. User-accepted removal, weakened policy, re-record + mode-accepted + undecided.
        let decisions = Decisions {
            mode: DecisionMode::Ask,
            mode_changes: Vec::new(),
            recovered: None,
            accepted: vec![
                AcceptedProposal {
                    proposal: "p-1".into(),
                    action: Action::RemoveInputs,
                    accepted_by: AcceptedBy::User,
                    at: "2026-12-25T00:00:00Z".into(),
                    reason: "drop flaky".into(),
                    changes: Some(vec!["removed input sha256:aaa".into()]),
                },
                AcceptedProposal {
                    proposal: "p-2".into(),
                    action: Action::SetPolicy,
                    accepted_by: AcceptedBy::User,
                    at: "2026-12-25T00:00:01Z".into(),
                    reason: "lower hidden".into(),
                    changes: Some(vec!["weakened: hidden_count 2 -> 0".into()]),
                },
                AcceptedProposal {
                    proposal: "p-3".into(),
                    action: Action::ReRecord,
                    accepted_by: AcceptedBy::User,
                    at: "2026-12-25T00:00:02Z".into(),
                    reason: "original changed".into(),
                    changes: None,
                },
                AcceptedProposal {
                    proposal: "p-4".into(),
                    action: Action::SetContract,
                    accepted_by: AcceptedBy::Auto,
                    at: "2026-12-25T00:00:03Z".into(),
                    reason: "auto fix".into(),
                    changes: Some(vec!["added rule \"r\": may-differ p in one input".into()]),
                },
            ],
            undecided: vec![UndecidedProposal {
                proposal: "p-5".into(),
                action: Action::SetContract,
                reason: "still waiting".into(),
                changes: Some(vec!["added rule \"w\": may-differ q in one input".into()]),
                rejected_before: None,
            }],
            differences: Some(BTreeMap::from([(AcceptedBy::Auto, 1)])),
        };

        // Status line: no redundant "verified. Passed.", undecided comes after verdict, user weakenings listed.
        let verified_entry = StatusEntry {
            unit: "calc".into(),
            source: "python".into(),
            status: UnitStatus::Verified,
            reasons: Vec::new(),
            unauthenticated_decisions: Vec::new(),
            contract_digest: None,
            policy_digest: None,
            decisions: decisions.clone(),
        };
        let status_text = text(|out| write_status_line(out, &verified_entry));
        assert!(!status_text.contains("verified. Passed."), "{status_text}");
        for needle in [
            "decision mode: ask",
            "p-1 remove-inputs",
            "p-2 set-policy",
            "p-3 re-record",
            "p-4 set-contract under auto",
            "1 proposal took effect without the user.",
        ] {
            assert!(
                status_text.contains(needle),
                "missing {needle}:\n{status_text}"
            );
        }
        let verdict_pos = status_text.find("\"calc\" (python): verified").unwrap();
        let user_pos = status_text.find("p-1 remove-inputs").unwrap();
        let waiting_pos = status_text.find("p-5 set-contract").unwrap();
        assert!(user_pos < verdict_pos, "{status_text}");
        assert!(waiting_pos > verdict_pos, "{status_text}");

        // Confidence: honest verdict (never bare "gate: passed"), undecided after verdict.
        let conf = ConfidenceResponse {
            units: vec![ConfidenceSummary {
                version: ata_types::confidence::CONFIDENCE_VERSION.into(),
                unit: "calc".into(),
                level: ConfidenceLevel::Medium,
                gate_passed: Some(true),
                outputs_matched: 2,
                outputs_total: 2,
                outputs_not_run: 0,
                ran_independently: IndependenceVerdict::Yes,
                independence_evidence: Vec::new(),
                components: Some(ConfidenceComponents {
                    mode: Some(VerificationMode::Default),
                    tool: None,
                    defaults: None,
                    arms: Vec::new(),
                    sealed: SealedSummary {
                        status: "pass".into(),
                        batch_size: 1,
                        remaining: 0,
                        reason: None,
                    },
                    execution_isolation: ExecutionIsolation::default(),
                    copy_scan: CopyScanSummary {
                        status: "pass".into(),
                        match_count: 0,
                        too_small_files: Vec::new(),
                        reason: None,
                    },
                    checkers: Vec::new(),
                    comparison: ComparisonSummary {
                        source: ComparisonSource::Contract,
                        key_order: true,
                        messages: true,
                        error_native: true,
                        has_contract_relaxations: true,
                        errors_checked_by_kind_only: 0,
                    },
                    stale: false,
                    stale_reasons: Vec::new(),
                    decisions: Some(decisions.clone()),
                }),
            }],
        };
        let conf_text = text(|out| write_confidence(out, &conf));
        assert!(!conf_text.contains("gate: passed\n"), "{conf_text}");
        assert!(
            conf_text.contains("1 difference was accepted by the agent's decision (mode auto)."),
            "{conf_text}"
        );
        let conf_verdict = conf_text.find("gate: Passed.").unwrap();
        let conf_waiting = conf_text.find("p-5 set-contract").unwrap();
        assert!(conf_waiting > conf_verdict, "{conf_text}");

        // Gate: undecided after verdict.
        let gate_text = text(|out| {
            write_gate(
                out,
                &sample_gate(true, None),
                &decisions,
                None,
                None,
                None,
                Some(ComparisonInForce::default()),
                0,
                None,
                None,
                None,
                None,
                false,
            )
        });
        let gate_verdict = gate_text.find("Gate for \"calc\": Passed.").unwrap();
        let gate_waiting = gate_text.find("p-5 set-contract").unwrap();
        assert!(gate_waiting > gate_verdict, "{gate_text}");
    }
}
