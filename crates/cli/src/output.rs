//! Human and JSON rendering of kernel responses, plus next-step hints.

use std::io::{self, Write};

use ata_runtime::SourceDefaults;
use ata_types::{
    api::{CompareResponse, StatusEntry, ToolOrigin, ToolProvenance, UnitStatus},
    compare::{CompareReport, ComparisonInForce, ComparisonSource},
    confidence::{ConfidenceResponse, IndependenceSummary},
    contract::CompareSettings,
    json::{canonical_json, serde_json::Value},
    policy::{DefaultsProvenance, ToolCheckerSpec, ToolPolicyDefaults, VerificationMode},
    state::GateEvent,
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

pub(crate) fn write_context(out: &mut impl Write, envelope: &Value) -> io::Result<()> {
    let unit = envelope["unit"].as_str().unwrap_or("?");
    let source = envelope["source"].as_str().unwrap_or("?");
    let tool = envelope["tool"].as_str().unwrap_or("?");
    let target = envelope["target"].as_str().unwrap_or("?");
    let phase = envelope["phase"].as_str().unwrap_or("?");
    let status = envelope["status"].as_str().unwrap_or("?");
    writeln!(
        out,
        "Context for {unit:?} ({source} -> {target}, tool {tool:?})"
    )?;
    writeln!(out, "  phase: {phase}")?;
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
mod tests;
