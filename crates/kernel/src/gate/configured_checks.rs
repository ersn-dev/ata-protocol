//! Configured checker execution: effective check resolution, copy-scan reasons and evidence redaction.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{CopyScanReport, CopyScanStatus};
use ata_types::json::{canonical_json, digest, is_digest, serde_json::json};
use ata_types::policy::{CheckPolicy, CheckScenarios, CheckersSource, VerificationMode};
use ata_types::scenario::is_name;
use ata_types::sides::{CheckerRequest, ComponentIdentity, EvidenceItem, EvidenceStatus};

use super::Attempt;
use crate::{EVIDENCE_SCHEMA, Kernel, side_failure};

impl Kernel {
    pub(super) fn run_configured_checks(
        &mut self,
        unit: &str,
        revision: &str,
        checks: &BTreeMap<String, CheckPolicy>,
        eligible_ids: &[String],
        prepared: bool,
        attempt: &mut Attempt,
    ) {
        if checks.is_empty() {
            return;
        }
        let checkers = match self.target.checkers() {
            Ok(list) => list,
            Err(err) => {
                if prepared {
                    attempt.reason(side_failure("target.checkers", err).to_string());
                }
                return;
            }
        };
        let mut known_checkers: BTreeMap<String, ComponentIdentity> = BTreeMap::new();
        for identity in checkers {
            if !is_name(&identity.name)
                || identity.version.is_empty()
                || !is_digest(&identity.digest)
            {
                if prepared {
                    attempt.reason(format!(
                        "target declared invalid checker identity {:?}",
                        identity.name
                    ));
                }
                return;
            }
            if known_checkers
                .insert(identity.name.clone(), identity)
                .is_some()
            {
                if prepared {
                    attempt.reason("target declared duplicate checker names");
                }
                return;
            }
        }
        let mut kernel_bound = BTreeMap::new();
        if let Some(baseline) = &attempt.event.baseline_digest {
            kernel_bound.insert("baseline-set".to_owned(), baseline.clone());
        }
        if let Some(contract) = &attempt.event.contract_digest {
            kernel_bound.insert("contract".to_owned(), contract.clone());
        }
        if let Some(policy_digest) = &attempt.event.policy_digest {
            kernel_bound.insert("policy".to_owned(), policy_digest.clone());
        }

        for (check_id, spec) in checks {
            let scenario_ids = match &spec.scenarios {
                CheckScenarios::Selection => eligible_ids.to_vec(),
                CheckScenarios::Explicit(ids) => {
                    let mut sorted = ids.clone();
                    sorted.sort();
                    sorted
                }
            };
            let expected_scenarios_digest = digest(
                canonical_json(&json!(scenario_ids))
                    .expect("check scenario ids are canonicalizable"),
            );
            let overlaps_hidden = !attempt.hidden_ids.is_empty()
                && scenario_ids
                    .iter()
                    .any(|id| attempt.hidden_ids.contains(id));
            let Some(expected_identity) = known_checkers.get(&spec.checker.name) else {
                if prepared {
                    attempt.reason(format!(
                        "check {check_id:?} references unknown checker {:?}",
                        spec.checker.name
                    ));
                }
                continue;
            };
            // Never run a checker the approved policy does not pin: an edited command could pass.
            if expected_identity.digest != spec.checker.digest {
                if prepared {
                    attempt.reason(format!(
                        "check {check_id:?} pins checker {:?} at {}, but the target declares {}",
                        spec.checker.name, spec.checker.digest, expected_identity.digest
                    ));
                }
                continue;
            }
            let not_run_bound = || -> BTreeMap<String, String> {
                kernel_bound
                    .iter()
                    .filter(|(k, _)| spec.bound.contains(k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            };
            if !prepared {
                let full_item = EvidenceItem {
                    schema: EVIDENCE_SCHEMA.to_owned(),
                    check: Some(check_id.clone()),
                    kind: spec.kind.clone(),
                    claim: format!("target preparation failed before check {check_id:?} ran"),
                    scenarios_digest: expected_scenarios_digest,
                    checker: expected_identity.clone(),
                    bound: not_run_bound(),
                    status: EvidenceStatus::NotRun,
                };
                let public_item = redact_evidence_item(&full_item, overlaps_hidden);
                attempt.full_items.push(full_item);
                attempt.public_items.push(public_item);
                continue;
            }
            let request = CheckerRequest {
                check: check_id.clone(),
                kind: spec.kind.clone(),
                checker: spec.checker.name.clone(),
                scenario_ids,
                kernel_bound: kernel_bound.clone(),
                bound_keys: spec.bound.clone(),
            };
            match self
                .target
                .run_check(unit.to_owned(), revision.to_owned(), request)
            {
                Err(err) => {
                    let full_reason = format!("check {check_id:?} failed: {}", err.message);
                    if overlaps_hidden {
                        attempt.reason_split(format!("check {check_id:?} failed"), full_reason);
                    } else {
                        attempt.reason(full_reason);
                    }
                    let full_item = EvidenceItem {
                        schema: EVIDENCE_SCHEMA.to_owned(),
                        check: Some(check_id.clone()),
                        kind: spec.kind.clone(),
                        claim: format!("check {check_id:?} did not complete: {}", err.message),
                        scenarios_digest: expected_scenarios_digest,
                        checker: expected_identity.clone(),
                        bound: not_run_bound(),
                        status: EvidenceStatus::NotRun,
                    };
                    let public_item = redact_evidence_item(&full_item, overlaps_hidden);
                    attempt.full_items.push(full_item);
                    attempt.public_items.push(public_item);
                }
                Ok(item) => {
                    let expected_keys: BTreeSet<&str> =
                        spec.bound.iter().map(String::as_str).collect();
                    let actual_keys: BTreeSet<&str> =
                        item.bound.keys().map(String::as_str).collect();
                    let kernel_bound_matches = ["baseline-set", "contract", "policy"]
                        .into_iter()
                        .filter(|k| expected_keys.contains(k))
                        .all(|k| {
                            kernel_bound
                                .get(k)
                                .is_some_and(|v| item.bound.get(k) == Some(v))
                        });
                    let valid = item.schema == EVIDENCE_SCHEMA
                        && item.check.as_deref() == Some(check_id.as_str())
                        && item.kind == spec.kind
                        && &item.checker == expected_identity
                        && item.scenarios_digest == expected_scenarios_digest
                        && !item.claim.is_empty()
                        && actual_keys == expected_keys
                        && item.bound.values().all(|v| is_digest(v))
                        && kernel_bound_matches;
                    if !valid {
                        attempt.reason(format!(
                            "check {check_id:?} returned invalid or mismatched evidence item"
                        ));
                    } else {
                        let public_item = redact_evidence_item(&item, overlaps_hidden);
                        if item.status != EvidenceStatus::Pass {
                            let full_reason = format!("check {check_id:?} failed: {}", item.claim);
                            if overlaps_hidden {
                                attempt.reason_split(
                                    format!("check {check_id:?} failed"),
                                    full_reason,
                                );
                            } else {
                                attempt.reason(full_reason);
                            }
                        }
                        attempt.full_items.push(item);
                        attempt.public_items.push(public_item);
                    }
                }
            }
        }
    }
}

pub(super) fn redact_evidence_item(item: &EvidenceItem, redact: bool) -> EvidenceItem {
    if !redact {
        return item.clone();
    }
    let mut copy = item.clone();
    copy.claim = match item.status {
        EvidenceStatus::Pass => "configured check passed".to_owned(),
        EvidenceStatus::Fail => "configured check failed".to_owned(),
        EvidenceStatus::NotRun => "configured check not run".to_owned(),
    };
    copy
}

pub(super) fn copy_scan_failure_reason(scan: &CopyScanReport) -> Option<String> {
    if scan.status != CopyScanStatus::Fail {
        return None;
    }
    if let Some(first) = scan.matches.first() {
        Some(format!(
            "copy scan detected match in {} (from {}): {}",
            first.target_path, first.original_path, first.snippet
        ))
    } else if let Some(reason) = &scan.reason {
        Some(format!("copy scan failed: {reason}"))
    } else {
        Some("copy scan failed".to_owned())
    }
}

pub(super) fn resolve_effective_checks(
    tool_checkers: &[ata_types::policy::ToolCheckerSpec],
    policy: &ata_types::policy::GatePolicy,
    mode: VerificationMode,
) -> (BTreeMap<String, CheckPolicy>, CheckersSource) {
    let approved_checker_names: BTreeSet<&str> = policy
        .checks
        .values()
        .map(|check| check.checker.name.as_str())
        .collect();
    let mut effective: BTreeMap<String, CheckPolicy> = BTreeMap::new();
    let mut tool_count = 0usize;
    for spec in tool_checkers {
        if mode != VerificationMode::Strict && spec.optional {
            continue;
        }
        if policy.checks.contains_key(&spec.name)
            || approved_checker_names.contains(spec.name.as_str())
        {
            continue;
        }
        effective.insert(spec.name.clone(), spec.to_check_policy());
        tool_count += 1;
    }
    let has_approved = !policy.checks.is_empty();
    for (name, check) in &policy.checks {
        effective.insert(name.clone(), check.clone());
    }
    let source = match (tool_count > 0, has_approved) {
        (false, false) => CheckersSource::None,
        (true, false) => CheckersSource::Tool,
        (false, true) => CheckersSource::Approved,
        (true, true) => CheckersSource::Mixed,
    };
    (effective, source)
}
