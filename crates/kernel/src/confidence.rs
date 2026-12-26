//! Deterministic ordinal confidence summary (`v1`) and independence reporting (ADR-031).

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ErrorCode, ExecutionIsolation, IsolationMethod, ToolProvenance};
use ata_types::compare::ComparisonSource;
use ata_types::confidence::{
    ArmAgreement, CONFIDENCE_VERSION, CheckerKindSummary, ComparisonSummary, ConfidenceComponents,
    ConfidenceLevel, ConfidenceRequest, ConfidenceResponse, ConfidenceSummary, CopyScanSummary,
    IndependenceSummary, IndependenceVerdict, SealedSummary, is_no_original_invocation_kind,
};
use ata_types::contract::{Category, CompareSettings};
use ata_types::decisions::{AcceptedBy, Decisions};
use ata_types::json::{
    parse_strict,
    serde_json::{self, Value as Json},
};
use ata_types::policy::{DefaultsProvenance, VerificationMode};
use ata_types::scenario::Outcome as ResultOutcome;
use ata_types::sides::DiscoveredUnit;
use ata_types::state::GateEvent;

use crate::Kernel;
use crate::context::Context;

const SEPARATE_ORIGINAL_PRESENT_PREFIX: &str =
    "original sources are present in separate gate environment: ";

/// Minimal checker input for deterministic confidence evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckerEvalInput {
    /// Evidence item kind (e.g. `no-original-invocation` or `x-no-original-invocation`).
    pub kind: String,
    /// Checker status (`pass`, `fail`, or `not-run`).
    pub status: String,
}

/// Minimal comparison settings input for deterministic confidence evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparisonEvalInput {
    /// Whether map key order is compared.
    pub key_order: bool,
    /// Whether error messages are compared.
    pub messages: bool,
    /// Whether native error names are compared.
    pub error_native: bool,
    /// Whether the active contract contains any `may-differ` or `excluded` rule.
    pub has_contract_relaxations: bool,
}

/// Inputs to the deterministic `v1` confidence rule evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfidenceEvalInput {
    /// Outcome of the latest trusted gate, or `None` when no trusted gate exists.
    pub gate_passed: Option<bool>,
    /// Whether the latest gate is stale relative to current inputs, baseline, contract, or policy.
    pub stale: bool,
    /// Sealed layer status (`pass`, `fail`, `not-run`, or `unavailable`).
    pub sealed_status: String,
    /// Execution isolation metadata recorded by the gate.
    pub execution_isolation: ExecutionIsolation,
    /// Original paths unexpectedly present when running in `--env separate`.
    pub original_present_paths: Vec<String>,
    /// Copy-scan status (`pass`, `fail`, `not-run`, or `not-applicable`).
    pub copy_scan_status: String,
    /// Configured checker results.
    pub checkers: Vec<CheckerEvalInput>,
    /// Comparison settings in force and relaxation flag.
    pub comparison: ComparisonEvalInput,
    /// Whether the tool manifest was pinned via a snapshot (`false` for `--no-snapshot`).
    pub tool_snapshotted: bool,
    /// Whether any proposal of the unit was accepted under a decision mode.
    pub accepted_under_mode: bool,
}

/// Evaluate the honest independence verdict (`yes`, `no`, or `unknown`) per verification spec §6.6.
pub fn evaluate_independence_verdict(
    sealed_status: &str,
    isolation: &ExecutionIsolation,
    original_present_paths: &[String],
    copy_scan_status: &str,
    checkers: &[CheckerEvalInput],
    tool_snapshotted: bool,
) -> IndependenceVerdict {
    let no_orig_checker_failed = checkers
        .iter()
        .any(|c| is_no_original_invocation_kind(&c.kind) && c.status == "fail");
    if sealed_status == "fail"
        || (isolation.method == IsolationMethod::Separate && !original_present_paths.is_empty())
        || copy_scan_status == "fail"
        || no_orig_checker_failed
    {
        return IndependenceVerdict::No;
    }
    if tool_snapshotted
        && sealed_status == "pass"
        && matches!(
            isolation.method,
            IsolationMethod::TempDir | IsolationMethod::Separate
        )
        && isolation.original_absent_checked
        && copy_scan_status == "pass"
    {
        return IndependenceVerdict::Yes;
    }
    IndependenceVerdict::Unknown
}

/// Evaluate both the independence verdict and deterministic `v1` ordinal confidence level
/// per verification spec §6.6.
pub fn evaluate_confidence_v1(
    input: &ConfidenceEvalInput,
) -> (IndependenceVerdict, ConfidenceLevel) {
    let verdict = evaluate_independence_verdict(
        &input.sealed_status,
        &input.execution_isolation,
        &input.original_present_paths,
        &input.copy_scan_status,
        &input.checkers,
        input.tool_snapshotted,
    );
    let any_checker_failed = input.checkers.iter().any(|c| c.status == "fail");
    let all_checkers_passed = input.checkers.iter().all(|c| c.status == "pass");
    let level = if input.gate_passed != Some(true)
        || input.stale
        || verdict == IndependenceVerdict::No
        || any_checker_failed
    {
        ConfidenceLevel::None
    } else if verdict == IndependenceVerdict::Yes
        && input.execution_isolation.method == IsolationMethod::Separate
        && input.comparison.key_order
        && input.comparison.messages
        && input.comparison.error_native
        && !input.comparison.has_contract_relaxations
        && all_checkers_passed
        && !input.accepted_under_mode
    {
        ConfidenceLevel::High
    } else if verdict == IndependenceVerdict::Yes
        && matches!(
            input.execution_isolation.method,
            IsolationMethod::TempDir | IsolationMethod::Separate
        )
        && !any_checker_failed
    {
        ConfidenceLevel::Medium
    } else {
        ConfidenceLevel::Low
    };
    (verdict, level)
}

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

struct ExtractedIndependence {
    sealed: SealedSummary,
    execution_isolation: ExecutionIsolation,
    original_present_paths: Vec<String>,
    copy_scan: CopyScanSummary,
    checkers: Vec<CheckerEvalInput>,
    tool_snapshotted: bool,
    summary: IndependenceSummary,
}

fn extract_independence(report: &Json) -> ExtractedIndependence {
    let independence = report.get("independence");

    let sealed_val = independence.and_then(|v| v.get("sealed"));
    let sealed_status = sealed_val
        .and_then(|v| v.get("status"))
        .and_then(Json::as_str)
        .unwrap_or("not-run")
        .to_owned();
    let sealed_batch_size = sealed_val
        .and_then(|v| v.get("batch_size"))
        .and_then(Json::as_u64)
        .unwrap_or(0);
    let sealed_remaining = sealed_val
        .and_then(|v| v.get("remaining"))
        .and_then(Json::as_u64)
        .unwrap_or(0);
    let sealed_reason = sealed_val
        .and_then(|v| v.get("reason"))
        .and_then(Json::as_str)
        .map(str::to_owned);
    let sealed = SealedSummary {
        status: sealed_status.clone(),
        batch_size: sealed_batch_size,
        remaining: sealed_remaining,
        reason: sealed_reason.clone(),
    };

    let iso_val = independence.and_then(|v| v.get("execution_isolation"));
    let iso_method = match iso_val.and_then(|v| v.get("method")).and_then(Json::as_str) {
        Some("temp-dir") => IsolationMethod::TempDir,
        Some("separate") => IsolationMethod::Separate,
        _ => IsolationMethod::None,
    };
    let original_absent_checked = iso_val
        .and_then(|v| v.get("original_absent_checked"))
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let execution_isolation = ExecutionIsolation {
        method: iso_method,
        original_absent_checked,
    };

    let original_present_paths = extract_original_present_paths(report);

    let copy_scan_val = independence.and_then(|v| v.get("copy_scan"));
    let copy_scan_status = copy_scan_val
        .and_then(|v| v.get("status"))
        .and_then(Json::as_str)
        .unwrap_or("not-run")
        .to_owned();
    let too_small_files = copy_scan_val
        .and_then(|v| v.get("too_small_files"))
        .and_then(Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let copy_scan_reason = copy_scan_val
        .and_then(|v| v.get("reason"))
        .and_then(Json::as_str)
        .map(str::to_owned);
    let copy_scan_matches = copy_scan_val
        .and_then(|v| v.get("matches"))
        .and_then(Json::as_array);
    let match_count = copy_scan_matches.map_or(0, |arr| arr.len() as u64);
    let copy_scan = CopyScanSummary {
        status: copy_scan_status.clone(),
        too_small_files,
        reason: copy_scan_reason.clone(),
        match_count,
    };

    let items = report
        .get("items")
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let checkers: Vec<CheckerEvalInput> = items
        .iter()
        .filter_map(|item| {
            let kind = item.get("kind").and_then(Json::as_str)?;
            let status = item.get("status").and_then(Json::as_str)?;
            Some(CheckerEvalInput {
                kind: kind.to_owned(),
                status: status.to_owned(),
            })
        })
        .collect();

    let tool_snapshotted = report
        .get("tool")
        .and_then(|t| t.get("snapshotted"))
        .and_then(Json::as_bool)
        .unwrap_or(true);

    let verdict = evaluate_independence_verdict(
        &sealed_status,
        &execution_isolation,
        &original_present_paths,
        &copy_scan_status,
        &checkers,
        tool_snapshotted,
    );

    let mut evidence = Vec::new();
    if verdict == IndependenceVerdict::No {
        if sealed_status == "fail" {
            let failing_ids = failing_sealed_scenario_ids(report);
            if !failing_ids.is_empty() {
                for sid in failing_ids {
                    evidence.push(format!("sealed scenario failed: {sid}"));
                }
            } else if let Some(reason) = &sealed_reason {
                evidence.push(format!("sealed arm failed: {reason}"));
            } else {
                evidence.push("sealed arm failed".to_owned());
            }
        }
        if execution_isolation.method == IsolationMethod::Separate
            && !original_present_paths.is_empty()
        {
            evidence.push(format!(
                "original sources present in separate gate environment: {}",
                original_present_paths.join(", ")
            ));
        }
        if copy_scan_status == "fail" {
            let mut added_match = false;
            if let Some(matches) = copy_scan_matches {
                for m in matches {
                    if let (Some(kind), Some(target), Some(original), Some(snippet)) = (
                        m.get("kind").and_then(Json::as_str),
                        m.get("target_path").and_then(Json::as_str),
                        m.get("original_path").and_then(Json::as_str),
                        m.get("snippet").and_then(Json::as_str),
                    ) {
                        evidence.push(format!(
                            "copy scan match ({kind}): {target} matched {original} ({snippet})"
                        ));
                        added_match = true;
                    }
                }
            }
            if !added_match {
                if let Some(reason) = &copy_scan_reason {
                    evidence.push(format!("copy scan failed: {reason}"));
                } else {
                    evidence.push("copy scan failed".to_owned());
                }
            }
        }
        for item in items {
            let kind = item.get("kind").and_then(Json::as_str).unwrap_or("");
            let status = item.get("status").and_then(Json::as_str).unwrap_or("");
            if is_no_original_invocation_kind(kind) && status == "fail" {
                let label = item
                    .get("check")
                    .and_then(Json::as_str)
                    .or_else(|| {
                        item.get("checker")
                            .and_then(|c| c.get("name"))
                            .and_then(Json::as_str)
                    })
                    .unwrap_or("unknown");
                let claim = item.get("claim").and_then(Json::as_str).unwrap_or("failed");
                evidence.push(format!("checker {label} ({kind}) failed: {claim}"));
            }
        }
    }

    ExtractedIndependence {
        sealed,
        execution_isolation,
        original_present_paths,
        copy_scan,
        checkers,
        tool_snapshotted,
        summary: IndependenceSummary { verdict, evidence },
    }
}

/// Extract the honest independence summary and concrete failing evidence from a public
/// `evidence:1` gate report JSON value.
pub(crate) fn independence_from_report(report: &Json) -> IndependenceSummary {
    extract_independence(report).summary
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

fn summarize_checkers(checkers: &[CheckerEvalInput]) -> Vec<CheckerKindSummary> {
    let mut grouped: BTreeMap<&str, (u64, u64, u64)> = BTreeMap::new();
    for checker in checkers {
        let entry = grouped.entry(checker.kind.as_str()).or_default();
        match checker.status.as_str() {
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

impl Kernel {
    pub(super) fn confidence_in(
        &mut self,
        request: ConfidenceRequest,
    ) -> Result<ConfidenceResponse, ApiError> {
        let ctx = self.open()?;
        let units = match request.unit {
            Some(id) => vec![ctx.unit(&id)?],
            None => ctx.units(false),
        };
        let mut summaries = Vec::with_capacity(units.len());
        for discovered in units {
            let summary = self.unit_confidence(&ctx, &discovered)?;
            summaries.push(summary);
        }
        Ok(ConfidenceResponse { units: summaries })
    }

    fn unit_confidence(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
    ) -> Result<ConfidenceSummary, ApiError> {
        let unit = discovered.id.as_str();
        let Some((seq, gate)) = ctx.ledger.gate(unit) else {
            return Ok(ConfidenceSummary {
                version: CONFIDENCE_VERSION.to_owned(),
                unit: discovered.id.clone(),
                level: ConfidenceLevel::None,
                gate_passed: None,
                outputs_matched: 0,
                outputs_total: 0,
                outputs_not_run: 0,
                ran_independently: IndependenceVerdict::Unknown,
                independence_evidence: Vec::new(),
                components: None,
            });
        };
        let Some(report_digest) = gate.report_digest.as_deref() else {
            return Err(crate::invalid("gate event does not address its report"));
        };
        let report_text = ctx.object(report_digest)?;
        let report_json = parse_strict(&report_text)
            .map_err(|err| crate::invalid(format!("invalid gate report {report_digest}: {err}")))?;

        let extracted = extract_independence(&report_json);
        let arms = extract_arm_agreements(&report_json, &extracted.sealed.status);
        let checkers = summarize_checkers(&extracted.checkers);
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
            extracted.execution_isolation.method,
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

        let eval_input = ConfidenceEvalInput {
            gate_passed: Some(gate.passed),
            stale,
            sealed_status: extracted.sealed.status.clone(),
            execution_isolation: extracted.execution_isolation,
            original_present_paths: extracted.original_present_paths,
            copy_scan_status: extracted.copy_scan.status.clone(),
            checkers: extracted.checkers,
            comparison: ComparisonEvalInput {
                key_order: comparison.key_order,
                messages: comparison.messages,
                error_native: comparison.error_native,
                has_contract_relaxations: comparison.has_contract_relaxations,
            },
            tool_snapshotted: extracted.tool_snapshotted,
            accepted_under_mode: decisions
                .iter()
                .flat_map(|decisions| &decisions.accepted)
                .any(|entry| entry.accepted_by.mode().is_some()),
        };
        let (verdict, level) = evaluate_confidence_v1(&eval_input);

        Ok(ConfidenceSummary {
            version: CONFIDENCE_VERSION.to_owned(),
            unit: discovered.id.clone(),
            level,
            gate_passed: Some(gate.passed),
            outputs_matched,
            outputs_total,
            outputs_not_run,
            ran_independently: verdict,
            independence_evidence: extracted.summary.evidence,
            components: Some(ConfidenceComponents {
                arms,
                sealed: extracted.sealed,
                execution_isolation: extracted.execution_isolation,
                copy_scan: extracted.copy_scan,
                checkers,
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

    fn gate_staleness_reasons(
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
                    if ctx.ledger.untrusted_record(unit).is_some() {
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
        match self.target.revision(unit.to_owned()) {
            Ok(revision) if gate.target_revision.as_deref() == Some(&revision) => {}
            Ok(_) => reasons.push("target revision changed since gate".into()),
            Err(err) => reasons.push(if self.agent_channel {
                "target revision could not be verified".into()
            } else {
                format!(
                    "{}: target.revision: {}",
                    ErrorCode::SideFailure.as_str(),
                    err.message
                )
            }),
        }
        reasons
    }
}
