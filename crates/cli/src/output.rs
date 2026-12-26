//! Human-readable and canonical-JSON rendering of kernel responses for the CLI.

use std::io::{self, Write};

use ata_runtime::SourceDefaults;
use ata_types::{
    api::{
        AddInputsResponse, CompareResponse, RecordResponse, StatusEntry, ToolOrigin,
        ToolProvenance, UnitStatus,
    },
    compare::{CompareReport, ComparisonInForce, ComparisonSource},
    confidence::{ConfidenceResponse, IndependenceSummary},
    contract::CompareSettings,
    json::{canonical_json, serde_json::Value},
    policy::{DefaultsProvenance, ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    state::{Action, GateEvent, Proposal},
};

pub(crate) fn gate_next_hint(event: &GateEvent) -> String {
    if event.passed {
        return "ata confidence".into();
    }
    let has = |needle: &str| event.reasons.iter().any(|r| r.contains(needle));
    if has("insufficient unspent sealed") {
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

/// What to do after approving a proposal. A removal takes effect with the approval itself.
pub(crate) fn approved_next_hint(proposal: &Proposal) -> String {
    match proposal.action {
        Action::ReRecord => format!("ata record {}", proposal.unit),
        Action::RemoveInputs | Action::SetContract | Action::SetPolicy => {
            format!("ata gate {}", proposal.unit)
        }
    }
}

fn add_inputs_command(unit: &str) -> String {
    format!("ata add-inputs {unit} --inputs <FILE>")
}

pub(crate) fn write_record(out: &mut impl Write, response: &RecordResponse) -> io::Result<()> {
    writeln!(out, "Recorded {} baselines", response.recorded.len())?;
    for entry in &response.recorded {
        write!(out, "  {:?}: {}", entry.unit, entry.baseline_digest)?;
        match entry.added {
            Some(added) => writeln!(out, " ({added} inputs added)")?,
            None => writeln!(out)?,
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
    }
    Ok(())
}

/// `after_recovery`: the first pending candidate replaces no trusted baseline, so there is no
/// original to restore and only the decision helps.
pub(crate) fn record_next_hint(response: &RecordResponse, after_recovery: bool) -> String {
    if let Some(first) = response.pending.first() {
        if after_recovery {
            return format!(
                "ata show proposal {} && ata decide {} --approve",
                first.proposal, first.proposal
            );
        }
        format!(
            "restore the original, then run ata record {} again; if the change is wanted, run ata show proposal {} && ata decide {} --approve",
            first.unit, first.proposal, first.proposal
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

pub(crate) fn write_removal(out: &mut impl Write, proposal: &Proposal) -> io::Result<()> {
    show_proposal(out, proposal)?;
    writeln!(
        out,
        "The inputs count until you approve; no other command waits for the decision."
    )?;
    writeln!(
        out,
        "Next: ata show proposal {} && ata decide {} --approve",
        proposal.id, proposal.id
    )
}

pub(crate) fn show_seal_summary(report: &ata_runtime::SealUnitReport, target_count: usize) {
    let mut note = String::new();
    if report.budget_reached {
        note.push_str(&format!(
            " (budget reached; run 'ata seal {}' to add more)",
            report.response.unit
        ));
    }
    println!(
        "  {:?}: sealed {} fuzzed scenarios (target {}, {} unspent in pool){note}",
        report.response.unit, report.response.added, target_count, report.response.remaining
    );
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
pub(crate) fn show_gate(
    gate: &GateEvent,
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
) {
    let mut out = io::stdout().lock();
    let _ = write_gate(
        &mut out,
        gate,
        source,
        tool,
        comparison,
        comparison_in_force,
        errors_checked_by_kind_only,
        outputs,
        independence,
        mode,
        defaults,
        show_breakdown,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_gate(
    out: &mut impl Write,
    gate: &GateEvent,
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
    let result = if gate.passed { "passed" } else { "failed" };
    let counts: Vec<_> = gate
        .counts
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    writeln!(
        out,
        "Gate {result} for {:?}: {}",
        gate.unit,
        counts.join(", ")
    )?;
    if let Some(mode) = mode {
        writeln!(out, "  mode: {}", mode.as_str())?;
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
    Ok(())
}

pub(crate) fn show_confidence(response: &ConfidenceResponse) {
    let mut out = io::stdout().lock();
    let _ = write_confidence(&mut out, response);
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
                continue;
            }
            Some(passed) => {
                writeln!(out, "  gate: {}", if passed { "passed" } else { "failed" })?;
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
            if let Some(tool) = &components.tool
                && !tool.snapshotted
            {
                writeln!(out, "  tool: unpinned")?;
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
    }
    Ok(())
}

pub(crate) struct Output {
    pub(crate) json: bool,
}

impl Output {
    pub(crate) fn emit(&self, wire: impl FnOnce() -> Value, human: impl FnOnce()) {
        if self.json {
            println!("{}", canonical(wire()));
        } else {
            human();
        }
    }
}

pub(crate) fn canonical(value: Value) -> String {
    canonical_json(&value).expect("kernel responses contain valid JSON numbers")
}

pub(crate) fn show_comparison(report: &CompareReport) {
    for point in &report.points {
        for outcome in &point.outcomes {
            let rule = outcome
                .rule_id
                .as_deref()
                .map_or_else(String::new, |id| format!(" [{id}]"));
            println!(
                "  {} {}: {} {}{rule}",
                point.scenario_id,
                point.point,
                outcome.category.as_str(),
                outcome.status.as_str()
            );
            for diff in &outcome.differences {
                println!("    {}: {}", diff.path.escape_debug(), diff.kind.as_str());
                for (label, detail) in [("expected", &diff.expected), ("actual", &diff.actual)] {
                    if let Some(detail) = detail {
                        println!("      {label}: {}", detail.escape_debug());
                    }
                }
            }
        }
    }
    for record in &report.unexpected {
        println!(
            "  Unexpected record for {} ({})",
            record.scenario_id.escape_debug(),
            record.kind.as_str()
        );
    }
    for (scenario, reason) in &report.failures {
        println!("  Scenario failed: {scenario}: {}", reason.escape_debug());
    }
    for rule in &report.unapplied {
        println!("  Unapplied rule: {rule}");
    }
    for warning in &report.warnings {
        println!("  Warning: {}", warning.escape_debug());
    }
}

pub(crate) fn show_proposal(out: &mut impl Write, proposal: &Proposal) -> io::Result<()> {
    let action = match proposal.action {
        Action::ReRecord => "re-record",
        Action::RemoveInputs => "remove-inputs",
        Action::SetContract => "set-contract",
        Action::SetPolicy => "set-policy",
    };
    writeln!(
        out,
        "Proposal {}: {action} for {:?}",
        proposal.id, proposal.unit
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
        writeln!(out, "  removes input: {id}")?;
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
        state::GateEvent,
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
        assert!(text.contains("mode: default"), "{text}");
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
        assert!(text.contains("mode: strict"), "{text}");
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
        let shown = text(|out| write_record(out, &response));
        for line in [
            "Recorded 1 baselines\n",
            "  \"grown\": sha256:new (2 inputs added)\n",
            "  \"same\": unchanged\n",
            "  \"empty\": no inputs yet; add some with ata add-inputs empty --inputs <FILE> (after",
            "  \"changed\": not recorded: the original revision changed\n",
        ] {
            assert!(shown.contains(line), "{shown}");
        }

        let next = record_next_hint(&response, false);
        assert!(next.starts_with("restore the original"), "{next}");
        assert!(next.contains("ata decide p-1 --approve"), "{next}");
        assert_eq!(
            record_next_hint(&response, true),
            "ata show proposal p-1 && ata decide p-1 --approve"
        );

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
        let shown = text(|out| write_removal(out, &removal));
        for part in [
            "Proposal p-4: remove-inputs for \"calc\"\n",
            "  removes input: sha256:a\n  removes input: sha256:b\n",
            "  reason: \"wrong inputs\"\n",
            "ata decide p-4 --approve\n",
        ] {
            assert!(shown.contains(part), "{shown}");
        }
        assert_eq!(approved_next_hint(&removal), "ata gate calc");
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
}
