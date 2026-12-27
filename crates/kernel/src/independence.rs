//! Independence facts, gate-evidence extraction, and read-only gate summaries
//! (ADR-031, #180).

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{
    ApiError, ErrorCode, ExecutionIsolation, GateResponse, IsolationMethod, ToolProvenance,
};
use ata_types::compare::{CompareReport, ComparisonInForce, ComparisonSource};
use ata_types::contract::{Category, CompareSettings};
use ata_types::decisions::{AcceptedBy, Decisions};
use ata_types::independence::{
    ArmAgreement, CheckerKindSummary, ComparisonSummary, CopyScanSummary, GateComponents,
    GateSummaryRequest, GateSummaryResponse, IndependenceCheck, IndependenceCheckName,
    IndependenceFacts, IndependenceStatus, InputOrigins, SealedSummary, UnitGateSummary,
    is_no_original_invocation_kind,
};
use ata_types::json::{
    parse_strict,
    serde_json::{self, Value as Json},
};
use ata_types::policy::{DefaultsProvenance, VerificationMode};
use ata_types::scenario::Outcome as ResultOutcome;
use ata_types::sides::{DiscoveredUnit, MadeFrom, SideError};
use ata_types::state::GateEvent;

use crate::Kernel;
use crate::agent::agent_reason;
use crate::context::Context;

const SEPARATE_ORIGINAL_PRESENT_PREFIX: &str =
    "original sources are present in separate gate environment: ";

/// Compute `(matched, evaluated, not_run)` behavioral output agreement from outcome status
/// counts, excluding `excluded` outcomes and separating `not-run` from the denominator.
pub fn outputs_agreement(counts: &BTreeMap<String, u64>) -> (u64, u64, u64) {
    let matched = counts.get("match").copied().unwrap_or(0)
        + counts.get("differs-as-allowed").copied().unwrap_or(0)
        + counts.get("meets-new-expectation").copied().unwrap_or(0)
        + counts.get("meets-requirement").copied().unwrap_or(0);
    let evaluated_unmatched =
        counts.get("mismatch").copied().unwrap_or(0) + counts.get("missing").copied().unwrap_or(0);
    let not_run = counts.get("not-run").copied().unwrap_or(0);
    (matched, matched + evaluated_unmatched, not_run)
}

/// Extracted independence layers and arm summaries from a public `evidence:1` gate report.
pub(crate) struct GateLayers {
    pub(crate) independence: IndependenceFacts,
    pub(crate) sealed: SealedSummary,
    pub(crate) execution_isolation: ExecutionIsolation,
    pub(crate) copy_scan: CopyScanSummary,
    pub(crate) checkers: Vec<CheckerKindSummary>,
    pub(crate) arms: Vec<ArmAgreement>,
}

fn member<'a>(value: &'a Json, name: &str) -> &'a str {
    value.get(name).and_then(Json::as_str).unwrap_or_default()
}

fn report_items(report: &Json) -> &[Json] {
    report
        .get("items")
        .and_then(Json::as_array)
        .map_or(&[], Vec::as_slice)
}

fn report_sealed(report: &Json) -> SealedSummary {
    report
        .pointer("/independence/sealed")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(SealedSummary::not_run)
}

fn report_isolation(report: &Json) -> ExecutionIsolation {
    let isolation = report.pointer("/independence/execution_isolation");
    ExecutionIsolation {
        method: match isolation.map(|v| member(v, "method")) {
            Some("temp-dir") => IsolationMethod::TempDir,
            Some("separate") => IsolationMethod::Separate,
            _ => IsolationMethod::None,
        },
        original_absent_checked: isolation
            .and_then(|v| v.get("original_absent_checked"))
            .and_then(Json::as_bool)
            .unwrap_or(false),
    }
}

fn report_copy_scan(report: &Json) -> CopyScanSummary {
    let Some(scan) = report.pointer("/independence/copy_scan") else {
        return CopyScanSummary::not_run();
    };
    CopyScanSummary {
        status: scan
            .get("status")
            .and_then(Json::as_str)
            .unwrap_or("not-run")
            .to_owned(),
        too_small_files: scan
            .get("too_small_files")
            .and_then(Json::as_array)
            .map(|files| {
                files
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        reason: scan.get("reason").and_then(Json::as_str).map(str::to_owned),
        match_count: scan
            .get("matches")
            .and_then(Json::as_array)
            .map_or(0, |matches| matches.len() as u64),
    }
}

/// What a public `evidence:1` gate report says about the independence of the new program
/// (verification spec §6.6). `gate_passed` is the outcome of that gate. The reasons are the
/// report's own: an agent must not see them unredacted.
pub fn independence_facts(report: &Json, gate_passed: bool) -> IndependenceFacts {
    facts_from(
        report,
        gate_passed,
        &report_sealed(report),
        &report_isolation(report),
        &report_copy_scan(report),
    )
}

fn facts_from(
    report: &Json,
    gate_passed: bool,
    sealed: &SealedSummary,
    isolation: &ExecutionIsolation,
    copy_scan: &CopyScanSummary,
) -> IndependenceFacts {
    let checks = [
        original_left_out(report, isolation),
        copied_source(report, copy_scan),
        secret_inputs(report, gate_passed, sealed),
        checkers_check(report, gate_passed),
    ];
    IndependenceFacts::new(
        IndependenceCheckName::ALL
            .into_iter()
            .zip(checks)
            .map(|(check, (status, reason, evidence))| IndependenceCheck {
                check,
                status,
                // One line, whatever a reason of the report holds.
                reason: reason.replace(['\r', '\n'], " "),
                evidence,
            })
            .collect(),
    )
}

type CheckResult = (IndependenceStatus, String, Vec<String>);

fn result(status: IndependenceStatus, reason: impl Into<String>) -> CheckResult {
    (status, reason.into(), Vec::new())
}

fn original_left_out(report: &Json, isolation: &ExecutionIsolation) -> CheckResult {
    use IndependenceStatus::{Fail, NotApplicable, NotRun, Pass};
    if isolation.method == IsolationMethod::Separate {
        let present = extract_original_present_paths(report);
        if !present.is_empty() {
            return (
                Fail,
                "files of the original are in the separate environment".to_owned(),
                present
                    .iter()
                    .map(|path| format!("original file present: {path}"))
                    .collect(),
            );
        }
    }
    match isolation.method {
        IsolationMethod::None => {
            result(NotRun, "the new program did not run in a folder of its own")
        }
        _ if !isolation.original_absent_checked => {
            result(NotApplicable, "the manifest names no files of the original")
        }
        IsolationMethod::TempDir => result(
            Pass,
            "the files of the original were left out of the run folder",
        ),
        IsolationMethod::Separate => result(
            Pass,
            "the files of the original are not in the separate environment",
        ),
    }
}

fn copied_source(report: &Json, copy_scan: &CopyScanSummary) -> CheckResult {
    use IndependenceStatus::{Fail, NotApplicable, NotRun, Pass};
    match copy_scan.status.as_str() {
        "pass" => {
            let mut reason = "no copied source of the original was found".to_owned();
            match copy_scan.too_small_files.len() {
                0 => {}
                1 => reason.push_str("; 1 of its files is too small to check"),
                n => reason.push_str(&format!("; {n} of its files are too small to check")),
            }
            result(Pass, reason)
        }
        "fail" => {
            let mut evidence: Vec<String> = report
                .pointer("/independence/copy_scan/matches")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .map(|found| {
                    format!(
                        "copy scan match ({}): {} matched {} ({})",
                        member(found, "kind"),
                        member(found, "target_path"),
                        member(found, "original_path"),
                        member(found, "snippet")
                    )
                })
                .collect();
            if evidence.is_empty() {
                evidence.extend(copy_scan.reason.clone());
            }
            (
                Fail,
                "copied source of the original was found".to_owned(),
                evidence,
            )
        }
        status => result(
            match status {
                "not-applicable" => NotApplicable,
                _ => NotRun,
            },
            copy_scan
                .reason
                .as_deref()
                .unwrap_or("the check ended before the copy scan"),
        ),
    }
}

fn secret_inputs(report: &Json, gate_passed: bool, sealed: &SealedSummary) -> CheckResult {
    use IndependenceStatus::{Fail, NotRun, Pass};
    match sealed.status.as_str() {
        "pass" => result(
            Pass,
            match sealed.batch_size {
                1 => "1 secret input ran and passed".to_owned(),
                n => format!("{n} secret inputs ran and passed"),
            },
        ),
        "fail" => {
            let mut evidence: Vec<String> = failing_sealed_scenario_ids(report)
                .iter()
                .map(|id| format!("sealed scenario failed: {id}"))
                .collect();
            if evidence.is_empty() {
                evidence.extend(sealed.reason.clone());
            }
            (Fail, "not all secret inputs passed".to_owned(), evidence)
        }
        _ => result(
            NotRun,
            match &sealed.reason {
                Some(reason) => reason.as_str(),
                None if gate_passed => "secret inputs are turned off for this unit",
                None => "the check failed before any secret input ran",
            },
        ),
    }
}

/// Only checkers that look for calls to the original count here.
fn checkers_check(report: &Json, gate_passed: bool) -> CheckResult {
    use IndependenceStatus::{Fail, NotApplicable, NotRun, Pass};
    let found: Vec<&Json> = report_items(report)
        .iter()
        .filter(|item| is_no_original_invocation_kind(member(item, "kind")))
        .collect();
    let evidence: Vec<String> = found
        .iter()
        .filter(|item| member(item, "status") == "fail")
        .map(|item| {
            let label = item
                .get("check")
                .or_else(|| item.pointer("/checker/name"))
                .and_then(Json::as_str)
                .unwrap_or("unknown");
            let claim = item.get("claim").and_then(Json::as_str).unwrap_or("failed");
            format!("checker {label} ({}) failed: {claim}", member(item, "kind"))
        })
        .collect();
    if !evidence.is_empty() {
        return (
            Fail,
            "a checker for calls to the original failed".to_owned(),
            evidence,
        );
    }
    if found.iter().any(|item| member(item, "status") != "pass") {
        return result(NotRun, "a checker for calls to the original gave no result");
    }
    let configured = report
        .pointer("/defaults/checkers")
        .and_then(Json::as_str)
        .is_some_and(|source| source != "none");
    match found.len() {
        // A failed gate may have ended before a configured one ran.
        0 if !gate_passed && configured => {
            result(NotRun, "a checker for calls to the original gave no result")
        }
        0 => result(
            NotApplicable,
            "no checker for calls to the original is part of this check",
        ),
        1 => result(Pass, "1 checker found no call to the original"),
        n => result(Pass, format!("{n} checkers found no call to the original")),
    }
}

/// Keep what only a person may see out of `facts`: the reason of the secret inputs of a report
/// can hold the numbers of dropped inputs. `raw` is that reason as the report has it.
pub(crate) fn redact_facts(unit: &str, facts: &mut IndependenceFacts, raw: Option<&str>) {
    let Some(raw) = raw else {
        return;
    };
    let line = raw.replace(['\r', '\n'], " ");
    for check in &mut facts.checks {
        if check.check != IndependenceCheckName::SecretInputs {
            continue;
        }
        if check.reason == line {
            check.reason = agent_reason(unit, raw);
        }
        for found in &mut check.evidence {
            if found == raw {
                *found = agent_reason(unit, raw);
            }
        }
    }
}

/// Extract the independence facts and all concrete layer summaries from a public `evidence:1`
/// gate report JSON value.
pub(crate) fn gate_layers_from_report(report: &Json, gate_passed: bool) -> GateLayers {
    let sealed = report_sealed(report);
    let execution_isolation = report_isolation(report);
    let copy_scan = report_copy_scan(report);
    let independence = facts_from(
        report,
        gate_passed,
        &sealed,
        &execution_isolation,
        &copy_scan,
    );
    let arms = extract_arm_agreements(report, &sealed.status);
    let checkers = summarize_checkers(report_items(report));
    GateLayers {
        independence,
        sealed,
        execution_isolation,
        copy_scan,
        checkers,
        arms,
    }
}

fn extract_original_present_paths(report: &Json) -> Vec<String> {
    let mut paths = Vec::new();
    let Some(reasons) = report.get("reasons").and_then(Json::as_array) else {
        return paths;
    };
    for reason in reasons.iter().filter_map(Json::as_str) {
        if let Some(rest) = reason.strip_prefix(SEPARATE_ORIGINAL_PRESENT_PREFIX) {
            for part in rest.split(", ") {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    paths.push(trimmed.to_owned());
                }
            }
        } else if reason.contains("original_files present") {
            paths.push(reason.to_owned());
        }
    }
    paths
}

fn failing_sealed_scenario_ids(report: &Json) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    let Some(arms) = report.get("arms").and_then(Json::as_array) else {
        return ids;
    };
    for arm in arms {
        if arm.get("kind").and_then(Json::as_str) != Some("sealed") {
            continue;
        }
        let Some(points) = arm.get("points").and_then(Json::as_array) else {
            continue;
        };
        for point in points {
            let failing = point
                .get("outcomes")
                .and_then(Json::as_array)
                .is_some_and(|outcomes| {
                    outcomes.iter().any(|o| {
                        matches!(
                            o.get("status").and_then(Json::as_str),
                            Some("mismatch" | "missing" | "not-run")
                        )
                    })
                });
            if failing
                && let Some(sid) = point.get("scenario_id").and_then(Json::as_str)
                && seen.insert(sid.to_owned())
            {
                ids.push(sid.to_owned());
            }
        }
    }
    ids
}

fn extract_arm_agreements(report: &Json, sealed_status: &str) -> Vec<ArmAgreement> {
    let hidden_ind_status = report
        .get("independence")
        .and_then(|v| v.get("hidden"))
        .and_then(|v| v.get("status"))
        .and_then(Json::as_str);
    let Some(arms) = report.get("arms").and_then(Json::as_array) else {
        return Vec::new();
    };
    arms.iter()
        .filter_map(|arm| {
            let kind = arm.get("kind").and_then(Json::as_str)?.to_owned();
            let mut counts = BTreeMap::new();
            if let Some(obj) = arm.get("counts").and_then(Json::as_object) {
                for (k, v) in obj {
                    if let Some(n) = v.as_u64() {
                        counts.insert(k.clone(), n);
                    }
                }
            }
            let (matched, total, _not_run) = outputs_agreement(&counts);
            let has_fail_count = counts.get("mismatch").copied().unwrap_or(0) > 0
                || counts.get("missing").copied().unwrap_or(0) > 0;
            let has_not_run = counts.get("not-run").copied().unwrap_or(0) > 0;
            let has_unexpected = arm
                .get("unexpected")
                .and_then(Json::as_array)
                .is_some_and(|arr| !arr.is_empty());
            let has_reason = arm.get("reason").and_then(Json::as_str).is_some();

            let status = match kind.as_str() {
                "sealed" => sealed_status.to_owned(),
                "hidden" => {
                    if hidden_ind_status == Some("not-run") {
                        "not-run".to_owned()
                    } else if has_fail_count || has_not_run || has_reason {
                        "fail".to_owned()
                    } else {
                        "pass".to_owned()
                    }
                }
                _ => {
                    if has_fail_count || has_unexpected {
                        "fail".to_owned()
                    } else if has_not_run {
                        "not-run".to_owned()
                    } else if matched > 0 || !counts.is_empty() {
                        "pass".to_owned()
                    } else {
                        "not-run".to_owned()
                    }
                }
            };
            Some(ArmAgreement {
                kind,
                matched,
                total,
                counts,
                status,
            })
        })
        .collect()
}

fn summarize_checkers(items: &[Json]) -> Vec<CheckerKindSummary> {
    let mut grouped: BTreeMap<&str, (u64, u64, u64)> = BTreeMap::new();
    for item in items {
        let (Some(kind), Some(status)) = (
            item.get("kind").and_then(Json::as_str),
            item.get("status").and_then(Json::as_str),
        ) else {
            continue;
        };
        let entry = grouped.entry(kind).or_default();
        match status {
            "pass" => entry.0 += 1,
            "fail" => entry.1 += 1,
            _ => entry.2 += 1,
        }
    }
    grouped
        .into_iter()
        .map(|(kind, (passed, failed, not_run))| CheckerKindSummary {
            kind: kind.to_owned(),
            passed,
            failed,
            not_run,
        })
        .collect()
}

/// Accepted differences of the arms whose points the report shows; never the hidden one.
fn published_differences(report: &Json) -> BTreeMap<AcceptedBy, u64> {
    let mut counts = BTreeMap::new();
    let list = |value: &Json, name: &str| -> Vec<Json> {
        let items = value.get(name).and_then(Json::as_array);
        items.cloned().unwrap_or_default()
    };
    for arm in list(report, "arms") {
        for point in list(&arm, "points") {
            for outcome in list(&point, "outcomes") {
                if let Some(by) = outcome.get("accepted_by")
                    && let Ok(by) = serde_json::from_value(by.clone())
                {
                    *counts.entry(by).or_default() += 1;
                }
            }
        }
    }
    counts
}

fn count_report_errors_checked_by_kind_only(
    report: &Json,
    ctx: &Context,
    gate: &GateEvent,
    settings: CompareSettings,
) -> u64 {
    if settings.messages || settings.error_native {
        return 0;
    }
    let mut baseline_errors: BTreeSet<(String, String)> = BTreeSet::new();
    if let Some(b0_digest) = gate.baseline_digest.as_deref()
        && let Ok(b0) = ctx.baseline_set(b0_digest)
    {
        for obs in &b0.observations {
            if matches!(obs.observation.result, Some(ResultOutcome::Error(_))) {
                baseline_errors.insert((obs.scenario_id.clone(), obs.point.clone()));
            }
        }
        let root = ctx.ledger.gate_root(&gate.unit);
        for obs in ctx
            .ledger
            .revealed(&gate.unit)
            .iter()
            .filter(|revealed| Some(revealed.root) == root)
            .filter_map(|revealed| ctx.revealed_entries(&gate.unit, revealed).ok())
            .flatten()
            .flat_map(|entry| entry.observations)
        {
            if matches!(obs.observation.result, Some(ResultOutcome::Error(_))) {
                baseline_errors.insert((obs.scenario_id, obs.point));
            }
        }
    }
    let Some(arms) = report.get("arms").and_then(Json::as_array) else {
        return 0;
    };
    let mut count = 0u64;
    for arm in arms {
        let Some(points) = arm.get("points").and_then(Json::as_array) else {
            continue;
        };
        for point in points {
            let Some(outcomes) = point.get("outcomes").and_then(Json::as_array) else {
                continue;
            };
            let compared = outcomes.iter().any(|o| {
                !matches!(
                    o.get("status").and_then(Json::as_str),
                    Some("excluded" | "missing" | "not-run")
                )
            });
            if !compared {
                continue;
            }
            if point.get("baseline").is_some() || point.get("target").is_some() {
                if point.pointer("/baseline/result/error").is_some()
                    && point.pointer("/target/result/error").is_some()
                {
                    count += 1;
                }
            } else {
                let all_match = !outcomes.is_empty()
                    && outcomes
                        .iter()
                        .all(|o| o.get("status").and_then(Json::as_str) == Some("match"));
                if all_match
                    && let (Some(sid), Some(pt)) = (
                        point.get("scenario_id").and_then(Json::as_str),
                        point.get("point").and_then(Json::as_str),
                    )
                    && baseline_errors.contains(&(sid.to_owned(), pt.to_owned()))
                {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Count where a unit's compared inputs came from without exposing hidden scenario ids.
pub(crate) fn compute_input_origins(
    ctx: &Context,
    unit: &str,
    gate: &GateEvent,
    sealed_ran: u64,
) -> InputOrigins {
    let mut origins = InputOrigins {
        sealed: sealed_ran,
        ..InputOrigins::default()
    };
    if let Ok(Some(baseline)) = ctx.active_baseline(unit) {
        origins.start = baseline.inputs(MadeFrom::Start).len() as u64;
        origins.added = baseline.inputs(MadeFrom::Added).len() as u64;
        for revealed in ctx
            .ledger
            .revealed(unit)
            .iter()
            .filter(|r| r.root == baseline.root)
            .filter(|r| gate.revealed_digest.as_deref() != Some(r.digest.as_str()))
        {
            if let Ok(entries) = ctx.revealed_entries(unit, revealed) {
                origins.revealed += entries.len() as u64;
            }
        }
    }
    if let Some(digest) = gate.contract_digest.as_deref()
        && let Ok(contract) = ctx.contract_object(digest)
    {
        origins.new_requirement = contract.scenarios.len() as u64;
    }
    origins
}

impl Kernel {
    /// Read-only summary of the latest trusted gate and its concrete evidence layers.
    pub fn gate_summary(
        &mut self,
        request: GateSummaryRequest,
    ) -> Result<GateSummaryResponse, ApiError> {
        let ctx = self.open()?;
        let units = match request.unit {
            Some(id) => vec![ctx.unit(&id)?],
            None => ctx.units(false),
        };
        let mut summaries = Vec::with_capacity(units.len());
        for discovered in units {
            let summary = self.unit_gate_summary(&ctx, &discovered)?;
            summaries.push(summary);
        }
        Ok(GateSummaryResponse { units: summaries })
    }

    fn unit_gate_summary(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
    ) -> Result<UnitGateSummary, ApiError> {
        let unit = discovered.id.as_str();
        let runs = ctx.ledger.gate_runs(unit);
        let forced_runs = ctx.ledger.forced_gate_runs(unit);
        let rerun_refused_at = ctx.ledger.rerun_refused(unit).to_vec();
        let Some((seq, gate)) = ctx.ledger.gate(unit) else {
            return Ok(UnitGateSummary {
                unit: discovered.id.clone(),
                gate_passed: None,
                runs,
                forced_runs,
                rerun_refused_at,
                outputs_matched: 0,
                outputs_total: 0,
                outputs_not_run: 0,
                independence: None,
                components: None,
            });
        };
        let Some(report_digest) = gate.report_digest.as_deref() else {
            return Err(crate::invalid("gate event does not address its report"));
        };
        let report_text = ctx.object(report_digest)?;
        let report_json = parse_strict(&report_text)
            .map_err(|err| crate::invalid(format!("invalid gate report {report_digest}: {err}")))?;

        let mut layers = gate_layers_from_report(&report_json, gate.passed);
        if self.agent_channel {
            let sealed = &mut layers.sealed;
            redact_facts(unit, &mut layers.independence, sealed.reason.as_deref());
            if let Some(reason) = &mut sealed.reason {
                *reason = agent_reason(unit, reason);
            }
            // The counts of a batch that did not run could help to guess it.
            if sealed.status == "unavailable" {
                sealed.batches.clear();
            }
        }
        let (outputs_matched, outputs_total, outputs_not_run) = outputs_agreement(&gate.counts);

        let (settings, source, has_contract_relaxations) = match gate.contract_digest.as_deref() {
            Some(digest) => match ctx.contract_object(digest) {
                Ok(contract) => {
                    let has_relax = contract
                        .rules
                        .iter()
                        .any(|r| matches!(r.category, Category::MayDiffer | Category::Excluded));
                    (contract.compare, ComparisonSource::Contract, has_relax)
                }
                Err(_) => (
                    CompareSettings::default(),
                    ComparisonSource::Contract,
                    false,
                ),
            },
            None => {
                let has_tool_relax = !self
                    .target
                    .default_may_differ(&discovered.source)
                    .is_empty();
                match self.target.default_compare(&discovered.source) {
                    Some(settings) => (settings, ComparisonSource::Tool, has_tool_relax),
                    None => (
                        CompareSettings::default(),
                        ComparisonSource::Default,
                        has_tool_relax,
                    ),
                }
            }
        };
        let errors_checked_by_kind_only =
            count_report_errors_checked_by_kind_only(&report_json, ctx, gate, settings);
        let comparison = ComparisonSummary {
            key_order: settings.key_order,
            messages: settings.messages,
            error_native: settings.error_native,
            source,
            has_contract_relaxations,
            errors_checked_by_kind_only,
        };

        let stale_reasons = self.gate_staleness_reasons(
            ctx,
            discovered,
            seq,
            gate,
            layers.execution_isolation.method,
        );
        let stale = !stale_reasons.is_empty();

        let mode: Option<VerificationMode> = report_json
            .get("mode")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let defaults: Option<DefaultsProvenance> = report_json
            .get("defaults")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let tool: Option<ToolProvenance> = report_json
            .get("tool")
            .and_then(|v| serde_json::from_value(v.clone()).ok());

        let mut decisions: Option<Decisions> = report_json
            .get("decisions")
            .and_then(|v| v.to_string().parse().ok());
        if self.agent_channel
            && let Some(decisions) = &mut decisions
            && decisions.differences.is_some()
        {
            decisions.differences = Some(published_differences(&report_json));
        }

        Ok(UnitGateSummary {
            unit: discovered.id.clone(),
            gate_passed: Some(gate.passed),
            runs,
            forced_runs,
            rerun_refused_at,
            outputs_matched,
            outputs_total,
            outputs_not_run,
            independence: Some(layers.independence),
            components: Some(GateComponents {
                arms: layers.arms,
                sealed: layers.sealed,
                execution_isolation: layers.execution_isolation,
                copy_scan: layers.copy_scan,
                checkers: layers.checkers,
                comparison,
                stale,
                stale_reasons,
                mode,
                defaults,
                tool,
                decisions,
            }),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cached_gate_response(
        &self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        gate: &GateEvent,
        report_json: &Json,
        mode: VerificationMode,
        rerun_refused: bool,
        rerun_refused_at: Vec<String>,
    ) -> Result<GateResponse, ApiError> {
        let layers = gate_layers_from_report(report_json, gate.passed);
        let (outputs_matched, outputs_total, outputs_not_run) = outputs_agreement(&gate.counts);
        let arms_json = report_json.get("arms").and_then(Json::as_array);
        let comparison = arms_json.and_then(|arms| {
            arms.iter()
                .find(|a| a.get("kind").and_then(Json::as_str) == Some("visible"))
                .and_then(CompareReport::from_json)
        });
        let sealed_comparison = arms_json.and_then(|arms| {
            arms.iter()
                .find(|a| a.get("kind").and_then(Json::as_str) == Some("sealed"))
                .and_then(CompareReport::from_json)
        });
        let comparison_in_force = match gate.contract_digest.as_deref() {
            Some(digest) => match ctx.contract_object(digest) {
                Ok(contract) => ComparisonInForce {
                    settings: contract.compare,
                    source: ComparisonSource::Contract,
                },
                Err(_) => ComparisonInForce {
                    settings: CompareSettings::default(),
                    source: ComparisonSource::Contract,
                },
            },
            None => match self.target.default_compare(&discovered.source) {
                Some(settings) => ComparisonInForce {
                    settings,
                    source: ComparisonSource::Tool,
                },
                None => ComparisonInForce::default(),
            },
        };
        let errors_checked_by_kind_only = count_report_errors_checked_by_kind_only(
            report_json,
            ctx,
            gate,
            comparison_in_force.settings,
        );
        let tool: ToolProvenance = report_json
            .get("tool")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(|| ctx.ledger.tool_provenance(&ctx.session));
        let defaults: DefaultsProvenance = report_json
            .get("defaults")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let mut decisions = self.decisions(ctx, discovered)?;
        if let Some(cached_decisions) = report_json
            .get("decisions")
            .and_then(|v| v.to_string().parse::<Decisions>().ok())
        {
            decisions.differences = cached_decisions.differences;
        }
        let has_hidden_arm = arms_json.is_some_and(|arms| {
            arms.iter()
                .any(|a| a.get("kind").and_then(Json::as_str) == Some("hidden"))
        });
        let hidden_differences = has_hidden_arm.then(|| {
            let published = published_differences(report_json);
            let mut hidden = BTreeMap::new();
            if let Some(all) = &decisions.differences {
                for (&by, &total) in all {
                    let diff = total.saturating_sub(published.get(&by).copied().unwrap_or(0));
                    if diff > 0 {
                        hidden.insert(by, diff);
                    }
                }
            }
            hidden
        });

        let input_origins =
            compute_input_origins(ctx, &discovered.id, gate, layers.sealed.batch_size);

        Ok(GateResponse {
            event: gate.clone(),
            cached: true,
            rerun_refused,
            runs: ctx.ledger.gate_runs(&discovered.id),
            forced_runs: ctx.ledger.forced_gate_runs(&discovered.id),
            rerun_refused_at,
            source: discovered.source.clone(),
            tool,
            comparison,
            sealed_comparison,
            comparison_in_force,
            errors_checked_by_kind_only,
            outputs_matched,
            outputs_total,
            outputs_not_run,
            independence: layers.independence,
            sealed: layers.sealed,
            execution_isolation: layers.execution_isolation,
            copy_scan: layers.copy_scan,
            checkers: layers.checkers,
            arms: layers.arms,
            input_origins,
            mode,
            defaults,
            decisions,
            hidden_differences,
        })
    }

    pub(crate) fn gate_staleness_reasons(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        seq: u64,
        gate: &GateEvent,
        isolation_method: IsolationMethod,
    ) -> Vec<String> {
        let mut reasons =
            self.staleness_besides_target(ctx, discovered, seq, gate, isolation_method);
        let revision = self.target.revision(discovered.id.clone());
        reasons.extend(self.target_staleness(gate, revision));
        reasons
    }

    /// Why the target that has `revision` now is not the one that `gate` checked.
    pub(crate) fn target_staleness(
        &self,
        gate: &GateEvent,
        revision: Result<String, SideError>,
    ) -> Option<String> {
        match revision {
            Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => None,
            Ok(_) => Some("target revision changed since gate".into()),
            Err(err) => Some(if self.agent_channel {
                "target revision could not be verified".into()
            } else {
                format!(
                    "{}: target.revision: {}",
                    ErrorCode::SideFailure.as_str(),
                    err.message
                )
            }),
        }
    }

    /// Everything that makes `gate` stale except a changed target. It runs no program.
    pub(crate) fn staleness_besides_target(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        seq: u64,
        gate: &GateEvent,
        isolation_method: IsolationMethod,
    ) -> Vec<String> {
        let unit = discovered.id.as_str();
        let mut reasons = Vec::new();
        if ctx.history.trusted_from.is_none()
            && let Some(recovery) = ctx.history.recovery
        {
            reasons.push(recovery.description().to_owned());
        }
        if gate.baseline_digest.is_none() {
            if ctx.history.recovery.is_some() {
                reasons.push("baseline-free gate is not valid after recovery".into());
            }
            if ctx.ledger.active(unit).is_some() {
                reasons.push("baseline changed since gate".into());
            }
            let contract = ctx.ledger.contract(unit);
            if contract.is_none()
                || contract.is_some_and(|(_, approved)| *approved >= seq)
                || contract.map(|(digest, _)| digest) != gate.contract_digest.as_ref()
            {
                reasons.push("contract changed since gate".into());
            }
        } else {
            match ctx.ledger.active(unit) {
                None => {
                    if ctx.awaits_recovery(unit) {
                        reasons.push("historical baseline is unauthenticated".into());
                    } else {
                        reasons.push("no trusted baseline".into());
                    }
                }
                Some(active) => {
                    if active.seq >= seq || gate.baseline_digest.as_ref() != Some(&active.digest) {
                        reasons.push("baseline changed since gate".into());
                    }
                    if ctx.ledger.has_revealed_after(unit, active.root, seq) {
                        reasons.push("sealed scenarios revealed since gate".into());
                    }
                    match ctx.baseline(unit) {
                        Ok(trusted) => {
                            let baseline = &trusted.set;
                            if let Some(baseline_source) = &baseline.source
                                && baseline_source != &discovered.source
                            {
                                reasons.push(format!(
                                    "stale baseline: unit source changed from {:?} to {:?}",
                                    baseline_source, discovered.source
                                ));
                            }
                            if gate.original_revision.as_deref() != Some(&baseline.revision) {
                                reasons.push("original revision changed since gate".into());
                            }
                            if isolation_method != IsolationMethod::Separate {
                                match self
                                    .original
                                    .revision(unit.to_owned(), discovered.source.clone())
                                {
                                    Ok(revision) if revision == baseline.revision => {
                                        match self.unrecorded_inputs(ctx, &trusted) {
                                            Ok(None) => {}
                                            Ok(Some(reason)) => reasons.push(reason),
                                            Err(err) => reasons.push(if self.agent_channel {
                                                "scenario pool could not be verified".into()
                                            } else {
                                                err.to_string()
                                            }),
                                        }
                                    }
                                    Ok(_) => reasons.push("stale original revision".into()),
                                    Err(err) => reasons.push(if self.agent_channel {
                                        "original revision could not be verified".into()
                                    } else {
                                        format!(
                                            "{}: original.revision: {}",
                                            ErrorCode::SideFailure.as_str(),
                                            err.message
                                        )
                                    }),
                                }
                            }
                        }
                        Err(err) => reasons.push(if self.agent_channel {
                            "baseline could not be verified".into()
                        } else {
                            err.to_string()
                        }),
                    }
                }
            }
            let contract = ctx.ledger.contract(unit);
            if contract.is_some_and(|(_, approved)| *approved >= seq)
                || contract.map(|(digest, _)| digest) != gate.contract_digest.as_ref()
            {
                reasons.push("contract changed since gate".into());
            }
        }
        let policy = ctx.ledger.policy(unit);
        if policy.is_some_and(|(_, approved)| *approved >= seq)
            || policy.map(|(digest, _)| digest) != gate.policy_digest.as_ref()
        {
            reasons.push("policy changed since gate".into());
        }
        if ctx
            .ledger
            .current_snapshot_seq()
            .is_some_and(|snap_seq| snap_seq >= seq)
        {
            reasons.push("tool snapshot changed since gate".into());
        }
        if gate.passed
            && let Err(detail) = ctx.gate_evidence(gate)
        {
            reasons.push(if self.agent_channel {
                "gate evidence could not be verified".into()
            } else {
                detail
            });
        }
        let context_matches = gate.inputs_digest
            == self.context_digest(&ctx.session, unit, &discovered.source)
            || (isolation_method == IsolationMethod::Separate
                && gate.inputs_digest
                    == self.separate_context_digest(&ctx.session, unit, &discovered.source));
        if !context_matches {
            reasons.push("verification context changed since gate".into());
        }
        reasons
    }
}
