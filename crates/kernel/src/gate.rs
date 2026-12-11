use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ErrorCode};
use ata_types::compare::{CompareReport, CompareRequest, PlannedPoint};
use ata_types::contract::{Contract, Rule};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
    validate_plain,
};
use ata_types::policy::{CheckScenarios, GatePolicy};
use ata_types::protocol::{ComponentIdentity, EvidenceItem, EvidenceStatus, VerifierCheckRequest};
use ata_types::scenario::{
    ExecutionReply, PointObservation, Scenario, canonical_observation, is_name,
};
use ata_types::state::{GateEvent, StagedObject, StoreTransaction};

use crate::context::Context;
use crate::scope::{combined_plan, combined_scenarios, validate_contract_in_scope};
use crate::{EVIDENCE_SCHEMA, Kernel, error, role};

impl Kernel {
    pub(super) fn gate_checks(&mut self, unit: &str, ctx: &mut Context, attempt: &mut Attempt) {
        let contract = match ctx.active_contract(unit) {
            Ok(contract) => contract,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(err.to_string());
            }
        };
        attempt.event.contract = contract.digest();
        let policy = match ctx.active_policy(unit) {
            Ok(policy) => policy,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(err.to_string());
            }
        };
        attempt.event.policy = policy.digest();
        let baseline = match ctx.ledger.record(unit) {
            Some((_, baseline_digest)) => match ctx.baseline_set(baseline_digest) {
                Ok(set) => {
                    attempt.event.baseline = Some(baseline_digest.to_owned());
                    Some(set)
                }
                Err(err) => return attempt.reason(err.to_string()),
            },
            None if ctx.ledger.untrusted_record(unit) => {
                return attempt
                    .reason("historical baseline is unauthenticated; restore or adopt it instead");
            }
            None if ctx.history.recovery.is_some() => {
                return attempt.reason(
                    "baseline-free verification requires explicit confirmation after recovery",
                );
            }
            None if contract.digest().is_some() && !contract.scenarios.is_empty() => None,
            None => {
                attempt.reason("no trusted baseline for this scope");
                return;
            }
        };
        if let Err(err) = validate_contract_in_scope(&contract, baseline.as_ref()) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let scenarios = combined_scenarios(baseline.as_ref(), &contract);
        if let Err(err) = self.check_observes(&scenarios) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let source_revision = if let Some(baseline) = &baseline {
            let source_revision = match self.source.revision(unit.to_owned()) {
                Ok(revision) => revision,
                Err(err) => return attempt.reason(role("source.revision", err).to_string()),
            };
            attempt.event.source_revision = Some(source_revision.clone());
            if source_revision != baseline.revision {
                attempt.checks.bindings = "fail";
                return attempt.reason("stale original revision");
            }
            attempt.checks.bindings = "pass";

            // Bind the same original inputs; only approved exclusions relax observation equality.
            let mut sets = match self.record_original(
                vec![unit.to_owned()],
                Some(&mut attempt.original_observations),
            ) {
                Ok(sets) => sets,
                Err(err) => {
                    attempt.checks.baseline_reproduction = "fail";
                    return attempt.reason(err.to_string());
                }
            };
            let original = sets.pop().expect("one recording for one unit");
            if original.scope != baseline.scope
                || original.revision != baseline.revision
                || !original
                    .scenarios
                    .iter()
                    .map(|scenario| &scenario.scenario_id)
                    .eq(baseline
                        .scenarios
                        .iter()
                        .map(|scenario| &scenario.scenario_id))
            {
                attempt.checks.baseline_reproduction = "fail";
                return attempt.reason("original recording does not reproduce the baseline");
            }
            let reproduced = self.comparator.reproduce(CompareRequest {
                plan: crate::scope::baseline_plan(baseline),
                contract: contract.clone(),
                reply: Some(ExecutionReply {
                    observations: original.observations,
                    failures: Vec::new(),
                }),
            });
            if !reproduced.complete() || !reproduced.no_mismatch() {
                attempt.checks.baseline_reproduction = "fail";
                attempt.warnings = reproduced.warnings;
                return attempt.reason("original recording does not reproduce the baseline");
            }
            attempt.checks.baseline_reproduction = "pass";
            Some(source_revision)
        } else {
            attempt.checks.bindings = "pass";
            attempt.checks.baseline_reproduction = "not-applicable";
            None
        };

        let eligible_ids = eligible_ids(&scenarios);
        let eligible_set: BTreeSet<&str> = eligible_ids.iter().map(String::as_str).collect();
        for (check_id, spec) in &policy.checks {
            if let CheckScenarios::Explicit(ids) = &spec.scenarios
                && let Some(missing) = ids.iter().find(|id| !eligible_set.contains(id.as_str()))
            {
                attempt.checks.bindings = "fail";
                return attempt.reason(format!(
                    "check {check_id:?} references scenario {missing} which is not eligible in this scope"
                ));
            }
        }
        if policy.held_out > eligible_ids.len() as u64 {
            attempt.checks.bindings = "fail";
            return attempt.reason(format!(
                "gate policy requires {} held-out scenarios, but only {} are eligible",
                policy.held_out,
                eligible_ids.len()
            ));
        }

        if policy.held_out > 0 {
            let held_out = match held_out_partition(
                ctx.tx.as_mut(),
                unit,
                attempt.event.policy.as_deref(),
                attempt.event.contract.as_deref(),
                attempt.event.baseline.as_deref(),
                &eligible_ids,
                policy.held_out,
            ) {
                Ok(ids) => ids,
                Err(err) => {
                    attempt.checks.bindings = "fail";
                    return attempt.reason(err.to_string());
                }
            };
            let commitment = digest(
                canonical_json(&json!(held_out)).expect("held-out ids array is canonicalizable"),
            );
            attempt.held_out_ids = held_out;
            attempt.held_out_commitment = Some(commitment);
            attempt.held_out_status = "not-run";
            attempt.full_original_observations = attempt.original_observations.clone();
            if let Some(full_original) = attempt.full_original_observations.as_deref() {
                match filter_replay_records(full_original, &attempt.held_out_ids) {
                    Ok(public_original) => attempt.original_observations = Some(public_original),
                    Err(err) => {
                        attempt.checks.bindings = "fail";
                        return attempt.reason(err);
                    }
                }
            }
        }

        let plan_points = combined_plan(baseline.as_ref(), &contract);
        let (public_plan, full_plan) = build_arm_plans(
            &plan_points,
            &attempt.held_out_ids,
            attempt.held_out_commitment.as_deref(),
        );
        attempt.plan = Some(public_plan);
        attempt.full_plan = full_plan;

        let revision = match self.target.prepare(unit.to_owned()) {
            Ok(revision) => revision,
            Err(err) => {
                // The plan is frozen: report every planned point as not-run.
                if attempt.held_out_commitment.is_some() {
                    let (visible_report, held_out_report) =
                        self.compare_arms(plan_points, &contract, None, &attempt.held_out_ids);
                    attempt.report = Some(visible_report);
                    attempt.held_out_report = Some(held_out_report);
                    attempt.held_out_reason = Some("held-out arm was not run".into());
                } else {
                    attempt.report = Some(self.comparator.compare(CompareRequest {
                        plan: plan_points,
                        contract: contract.clone(),
                        reply: None,
                    }));
                }
                self.run_configured_checks(unit, "", &policy, &eligible_ids, false, attempt);
                return attempt.reason(role("target.prepare", err).to_string());
            }
        };
        attempt.event.target_revision = Some(revision.clone());
        let crate::ReplayOutcome {
            status: run,
            full_records,
            public_records,
            visible_report,
            held_out_report,
        } = self.replay(
            unit,
            revision.clone(),
            &scenarios,
            baseline.as_ref(),
            contract.clone(),
            true,
            &attempt.held_out_ids,
        );
        attempt.full_observations = if attempt.held_out_commitment.is_some() {
            Some(full_records.unwrap_or_else(|| "[]".into()))
        } else {
            None
        };
        attempt.observations = Some(public_records.unwrap_or_else(|| "[]".into()));
        let reached = run.is_ok();
        if let Err(err) = run {
            if attempt.held_out_ids.is_empty() {
                attempt.reason(err);
            } else {
                attempt.reason_split("target.run failed", err);
            }
        }

        if let Some(held_out_report) = held_out_report {
            attempt.held_out_status = if reached { "used" } else { "not-run" };
            let visible_complete = visible_report.complete();
            let held_out_complete = held_out_report.complete();
            let visible_no_mismatch = visible_report.no_mismatch();
            let held_out_no_mismatch = held_out_report.no_mismatch();
            let total_assertions = visible_report.assertions() + held_out_report.assertions();

            if visible_complete && held_out_complete {
                attempt.checks.completeness = "pass";
            } else {
                attempt.checks.completeness = "fail";
                if !visible_complete {
                    attempt.reason(
                        "port observations are incomplete: missing, unexpected or unusable records",
                    );
                }
                if !held_out_complete {
                    attempt.reason("held-out observations are incomplete");
                }
            }
            attempt.checks.comparison = if !(visible_no_mismatch && held_out_no_mismatch) {
                "fail"
            } else if reached {
                "pass"
            } else {
                "not-run"
            };
            if !visible_no_mismatch {
                attempt.reason("mismatches outside the approved contract");
            }
            if !held_out_no_mismatch {
                attempt.reason("held-out arm failed comparison");
            }
            if total_assertions == 0 {
                attempt.reason("the report evaluates no behavioral assertion");
            }
            attempt.held_out_reason = if !reached {
                Some("held-out arm was not run".into())
            } else if !held_out_complete {
                Some("held-out observations are incomplete".into())
            } else if !held_out_no_mismatch {
                Some("held-out arm failed comparison".into())
            } else {
                None
            };
            attempt.report = Some(visible_report);
            attempt.held_out_report = Some(held_out_report);
        } else {
            if visible_report.complete() {
                attempt.checks.completeness = "pass";
            } else {
                attempt.checks.completeness = "fail";
                attempt.reason(
                    "port observations are incomplete: missing, unexpected or unusable records",
                );
            }
            attempt.checks.comparison = if !visible_report.no_mismatch() {
                "fail"
            } else if reached {
                "pass"
            } else {
                "not-run"
            };
            if !visible_report.no_mismatch() {
                attempt.reason("mismatches outside the approved contract");
            }
            if visible_report.assertions() == 0 {
                attempt.reason("the report evaluates no behavioral assertion");
            }
            attempt.report = Some(visible_report);
        }

        self.run_configured_checks(unit, &revision, &policy, &eligible_ids, true, attempt);
        if !attempt.reasons().is_empty() {
            return;
        }

        let mut required = self.target.identity().checks;
        if !required.is_empty() {
            match self.target.check(unit.to_owned(), revision.clone()) {
                Err(err) => return attempt.reason(role("target.check", err).to_string()),
                Ok(mut checks) => {
                    required.sort_unstable();
                    checks.sort_unstable_by(|left, right| left.id.cmp(&right.id));
                    if required.windows(2).any(|pair| pair[0] == pair[1])
                        || !checks.iter().map(|check| &check.id).eq(required.iter())
                    {
                        attempt.reason("target checks did not match the required check ids");
                    } else {
                        for check in checks.into_iter().filter(|check| !check.passed) {
                            let detail = check
                                .detail
                                .as_deref()
                                .map_or_else(String::new, |detail| format!(": {detail}"));
                            attempt.reason(format!("check {:?} failed{detail}", check.id));
                        }
                    }
                }
            }
        }
        if !attempt.reasons().is_empty() {
            return;
        }
        if let Some(source_revision) = source_revision {
            match self.source.revision(unit.to_owned()) {
                Ok(after) if after == source_revision => {}
                Ok(_) => attempt.reason("original revision changed during gate"),
                Err(err) => attempt.reason(role("source.revision", err).to_string()),
            }
        }
        match self.target.revision(unit.to_owned()) {
            Ok(after) if after == revision => {}
            Ok(_) => attempt.reason("target revision changed during gate"),
            Err(err) => attempt.reason(role("target.revision", err).to_string()),
        }
    }

    fn run_configured_checks(
        &mut self,
        unit: &str,
        revision: &str,
        policy: &GatePolicy,
        eligible_ids: &[String],
        prepared: bool,
        attempt: &mut Attempt,
    ) {
        if policy.checks.is_empty() {
            return;
        }
        let verifiers = match self.target.verifiers() {
            Ok(list) => list,
            Err(err) => {
                if prepared {
                    attempt.reason(role("target.verifiers", err).to_string());
                }
                return;
            }
        };
        let mut known_verifiers: BTreeMap<String, ComponentIdentity> = BTreeMap::new();
        for identity in verifiers {
            if !is_name(&identity.name)
                || identity.version.is_empty()
                || !is_digest(&identity.digest)
            {
                if prepared {
                    attempt.reason(format!(
                        "target declared invalid verifier identity {:?}",
                        identity.name
                    ));
                }
                return;
            }
            if known_verifiers
                .insert(identity.name.clone(), identity)
                .is_some()
            {
                if prepared {
                    attempt.reason("target declared duplicate verifier names");
                }
                return;
            }
        }
        let mut kernel_bound = BTreeMap::new();
        if let Some(baseline) = &attempt.event.baseline {
            kernel_bound.insert("baseline-set".to_owned(), baseline.clone());
        }
        if let Some(contract) = &attempt.event.contract {
            kernel_bound.insert("contract".to_owned(), contract.clone());
        }
        if let Some(policy_digest) = &attempt.event.policy {
            kernel_bound.insert("policy".to_owned(), policy_digest.clone());
        }

        for (check_id, spec) in &policy.checks {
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
            let overlaps_held_out = !attempt.held_out_ids.is_empty()
                && scenario_ids
                    .iter()
                    .any(|id| attempt.held_out_ids.contains(id));
            let Some(expected_identity) = known_verifiers.get(&spec.verifier.name) else {
                if prepared {
                    attempt.reason(format!(
                        "check {check_id:?} references unknown verifier {:?}",
                        spec.verifier.name
                    ));
                }
                continue;
            };
            // Never run a verifier the approved policy does not pin: an edited command could pass.
            if expected_identity.digest != spec.verifier.digest {
                if prepared {
                    attempt.reason(format!(
                        "check {check_id:?} pins verifier {:?} at {}, but the target declares {}",
                        spec.verifier.name, spec.verifier.digest, expected_identity.digest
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
                    scenarios: expected_scenarios_digest,
                    verifier: expected_identity.clone(),
                    bound: not_run_bound(),
                    status: EvidenceStatus::NotRun,
                };
                let public_item = redact_evidence_item(&full_item, overlaps_held_out);
                attempt.full_items.push(full_item);
                attempt.public_items.push(public_item);
                continue;
            }
            let request = VerifierCheckRequest {
                check: check_id.clone(),
                kind: spec.kind.clone(),
                verifier: spec.verifier.name.clone(),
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
                    if overlaps_held_out {
                        attempt.reason_split(format!("check {check_id:?} failed"), full_reason);
                    } else {
                        attempt.reason(full_reason);
                    }
                    let full_item = EvidenceItem {
                        schema: EVIDENCE_SCHEMA.to_owned(),
                        check: Some(check_id.clone()),
                        kind: spec.kind.clone(),
                        claim: format!("check {check_id:?} did not complete: {}", err.message),
                        scenarios: expected_scenarios_digest,
                        verifier: expected_identity.clone(),
                        bound: not_run_bound(),
                        status: EvidenceStatus::NotRun,
                    };
                    let public_item = redact_evidence_item(&full_item, overlaps_held_out);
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
                        && &item.verifier == expected_identity
                        && item.scenarios == expected_scenarios_digest
                        && !item.claim.is_empty()
                        && actual_keys == expected_keys
                        && item.bound.values().all(|v| is_digest(v))
                        && kernel_bound_matches;
                    if !valid {
                        attempt.reason(format!(
                            "check {check_id:?} returned invalid or mismatched evidence item"
                        ));
                    } else {
                        let public_item = redact_evidence_item(&item, overlaps_held_out);
                        if item.status != EvidenceStatus::Pass {
                            let full_reason = format!("check {check_id:?} failed: {}", item.claim);
                            if overlaps_held_out {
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

fn redact_evidence_item(item: &EvidenceItem, redact: bool) -> EvidenceItem {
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

/// Kernel check statuses of one gate attempt.
struct Checks {
    bindings: &'static str,
    baseline_reproduction: &'static str,
    completeness: &'static str,
    comparison: &'static str,
}

pub(super) struct Attempt {
    event: GateEvent,
    checks: Checks,
    plan: Option<String>,
    full_plan: Option<String>,
    observations: Option<String>,
    full_observations: Option<String>,
    original_observations: Option<String>,
    full_original_observations: Option<String>,
    contract_state: Json,
    warnings: Vec<String>,
    report: Option<CompareReport>,
    held_out_report: Option<CompareReport>,
    held_out_reason: Option<String>,
    held_out_ids: BTreeSet<String>,
    held_out_commitment: Option<String>,
    held_out_status: &'static str,
    public_items: Vec<EvidenceItem>,
    full_items: Vec<EvidenceItem>,
    full_reasons: Vec<String>,
}

impl Attempt {
    pub(super) fn new(event: GateEvent, contract_state: Json) -> Self {
        Self {
            event,
            checks: Checks {
                bindings: "not-run",
                baseline_reproduction: "not-run",
                completeness: "not-run",
                comparison: "not-run",
            },
            plan: None,
            full_plan: None,
            observations: None,
            full_observations: None,
            original_observations: None,
            full_original_observations: None,
            contract_state,
            warnings: Vec::new(),
            report: None,
            held_out_report: None,
            held_out_reason: None,
            held_out_ids: BTreeSet::new(),
            held_out_commitment: None,
            held_out_status: "not-run",
            public_items: Vec::new(),
            full_items: Vec::new(),
            full_reasons: Vec::new(),
        }
    }

    fn reason(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.full_reasons.push(reason.clone());
        self.event.reasons.push(reason);
    }

    fn reason_split(&mut self, public_reason: impl Into<String>, full_reason: impl Into<String>) {
        self.event.reasons.push(public_reason.into());
        self.full_reasons.push(full_reason.into());
    }

    fn reasons(&self) -> &[String] {
        &self.event.reasons
    }

    /// Seal the attempt: the evidence report addresses the plan and replay records.
    pub(super) fn finish(
        mut self,
        at: String,
    ) -> (
        GateEvent,
        Vec<StagedObject>,
        Option<CompareReport>,
        Option<String>,
    ) {
        let event = &mut self.event;
        event.passed = event.reasons.is_empty();
        event.at = at;
        event.plan = self.plan.as_deref().map(digest);
        event.observations = self.observations.as_deref().map(digest);
        let mut bound = serde_json_map();
        if let Some(baseline) = &event.baseline {
            bound.insert("baseline-set".into(), json!(baseline));
        }
        if let Some(contract) = &event.contract {
            bound.insert("contract".into(), json!(contract));
        }
        if let Some(policy) = &event.policy {
            bound.insert("policy".into(), json!(policy));
        }
        let mut independence =
            json!({"fresh": false, "independent_generators": [], "execution_isolation": false});
        if let Some(commitment) = &self.held_out_commitment {
            independence["held_out"] = json!({
                "commitment": commitment,
                "status": self.held_out_status,
            });
        }
        let mut arms = Vec::new();
        if let Some(visible) = &self.report {
            arms.push(visible.to_json());
        }
        if let Some(held_out) = &self.held_out_report {
            let mut held_out_arm = json!({
                "kind": "held-out",
                "counts": held_out.counts(),
                "points": [],
                "unapplied": [],
            });
            if let Some(reason) = &self.held_out_reason {
                held_out_arm["reason"] = json!(reason);
            }
            arms.push(held_out_arm);
        }
        let checks = &self.checks;
        let mut report = json!({
            "schema": EVIDENCE_SCHEMA,
            "context": event.context,
            "passed": event.passed,
            "bound": bound,
            "contract": self.contract_state,
            "kernel_checks": {
                "bindings": checks.bindings,
                "baseline_reproduction": checks.baseline_reproduction,
                "completeness": checks.completeness,
                "comparison": checks.comparison,
            },
            "independence": independence.clone(),
            "items": self.public_items.iter().map(EvidenceItem::to_json).collect::<Vec<_>>(),
            "arms": arms,
        });
        if let Some(plan) = &event.plan {
            report["arm_plan"] = json!(plan);
        }
        if let Some(observations) = &event.observations {
            report["port_observations"] = json!(observations);
        }
        let original_digest = self.original_observations.as_deref().map(digest);
        if let Some(digest) = &original_digest {
            report["original_observations"] = json!(digest);
        }
        if !event.reasons.is_empty() {
            report["reasons"] = json!(event.reasons);
        }
        if self.report.is_some() || self.held_out_report.is_some() {
            let mut combined: BTreeMap<String, u64> = BTreeMap::new();
            for arm in self.report.iter().chain(self.held_out_report.iter()) {
                for (status, n) in arm.counts() {
                    *combined.entry(status.to_owned()).or_default() += n as u64;
                }
            }
            event.counts = combined;
        }
        let mut public_warnings = self.warnings.clone();
        if self.report.is_some() || !public_warnings.is_empty() {
            public_warnings.extend(self.report.iter().flat_map(|r| r.warnings.iter().cloned()));
            report["warnings"] = json!(public_warnings);
        }

        let private_bundle = self.full_plan.as_ref().map(|full_plan| {
            let mut full_arms = Vec::new();
            if let Some(visible) = &self.report {
                full_arms.push(visible.to_json());
            }
            if let Some(held_out) = &self.held_out_report {
                full_arms.push(held_out.to_json());
            }
            let mut full_report = json!({
                "schema": EVIDENCE_SCHEMA,
                "context": event.context,
                "passed": event.passed,
                "bound": bound,
                "contract": self.contract_state,
                "kernel_checks": {
                    "bindings": checks.bindings,
                    "baseline_reproduction": checks.baseline_reproduction,
                    "completeness": checks.completeness,
                    "comparison": checks.comparison,
                },
                "independence": independence,
                "items": self.full_items.iter().map(EvidenceItem::to_json).collect::<Vec<_>>(),
                "arms": full_arms,
                "arm_plan": digest(full_plan),
            });
            if let Some(full_obs) = &self.full_observations {
                full_report["port_observations"] = json!(digest(full_obs));
            }
            if let Some(full_orig) = &self.full_original_observations {
                full_report["original_observations"] = json!(digest(full_orig));
            }
            if !self.full_reasons.is_empty() {
                full_report["reasons"] = json!(self.full_reasons);
            }
            let mut full_warnings = self.warnings;
            if self.report.is_some() || self.held_out_report.is_some() || !full_warnings.is_empty() {
                full_warnings.extend(
                    self.report
                        .iter()
                        .chain(self.held_out_report.iter())
                        .flat_map(|r| r.warnings.iter().cloned()),
                );
                full_report["warnings"] = json!(full_warnings);
            }
            let held_out_list: Vec<&str> = self.held_out_ids.iter().map(String::as_str).collect();
            let bundle = json!({
                "held_out_commitment": self.held_out_commitment,
                "held_out_ids": held_out_list,
                "full_plan": parse_strict(full_plan).expect("full plan is valid JSON"),
                "full_port_observations": self.full_observations.as_deref().map(|s| parse_strict(s).expect("full port observations are valid JSON")),
                "full_original_observations": self.full_original_observations.as_deref().map(|s| parse_strict(s).expect("full original observations are valid JSON")),
                "full_report": full_report,
            });
            canonical_json(&bundle).expect("private bundle is canonicalizable")
        });

        let report = canonical_json(&report).expect("report is canonicalizable");
        let report_digest = digest(&report);
        event.report = Some(report_digest.clone());
        let objects = [
            event.plan.clone().zip(self.plan),
            event.observations.clone().zip(self.observations),
            original_digest.zip(self.original_observations),
            Some((report_digest, report)),
        ]
        .into_iter()
        .flatten()
        .map(|(digest, text)| StagedObject { digest, text })
        .collect();
        (self.event, objects, self.report, private_bundle)
    }
}

fn sample_index(tx: &dyn StoreTransaction, bound: usize) -> Result<usize, ApiError> {
    if bound <= 1 {
        return Ok(0);
    }
    let bound = bound as u64;
    let limit = (u64::MAX / bound) * bound;
    loop {
        let bytes = tx.random_bytes(8)?;
        let arr: [u8; 8] = bytes.try_into().map_err(|_| {
            error(
                ErrorCode::StorageFailure,
                "random_bytes returned wrong length",
            )
        })?;
        let value = u64::from_le_bytes(arr);
        if value < limit {
            return Ok((value % bound) as usize);
        }
    }
}

fn sample_held_out(
    tx: &dyn StoreTransaction,
    eligible_ids: &[String],
    k: usize,
) -> Result<Vec<String>, ApiError> {
    let mut pool = eligible_ids.to_vec();
    let n = pool.len();
    for i in 0..k {
        let offset = sample_index(tx, n - i)?;
        pool.swap(i, i + offset);
    }
    pool.truncate(k);
    pool.sort();
    Ok(pool)
}

/// Distinct eligible scenario ids in canonical order.
pub(super) fn eligible_ids(scenarios: &[Scenario]) -> Vec<String> {
    scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Kernel-private key and binding of the held-out partition for one set of bound inputs.
///
/// The partition is drawn once per binding and reused by every later gate and agent view,
/// so repeated gating cannot expose a different visible complement each time.
fn partition_binding(
    unit: &str,
    policy: Option<&str>,
    contract: Option<&str>,
    baseline: Option<&str>,
    eligible_ids: &[String],
) -> (String, Json) {
    let eligible = digest(canonical_json(&json!(eligible_ids)).expect("ids are canonicalizable"));
    let binding = json!({
        "scope": unit,
        "policy": policy,
        "contract": contract,
        "baseline": baseline,
        "eligible": eligible,
    });
    let key = digest(canonical_json(&binding).expect("binding is canonicalizable"));
    (format!("held-out-{}", &key[7..]), binding)
}

/// The persisted partition for this binding, if one was drawn; a malformed record is a state
/// error, never a reason to draw again.
pub(super) fn persisted_partition(
    tx: &dyn StoreTransaction,
    unit: &str,
    policy: Option<&str>,
    contract: Option<&str>,
    baseline: Option<&str>,
    eligible_ids: &[String],
    k: u64,
) -> Result<Option<BTreeSet<String>>, ApiError> {
    let (key, binding) = partition_binding(unit, policy, contract, baseline, eligible_ids);
    read_partition(tx, key, &binding, eligible_ids, k)
}

fn read_partition(
    tx: &dyn StoreTransaction,
    key: String,
    binding: &Json,
    eligible_ids: &[String],
    k: u64,
) -> Result<Option<BTreeSet<String>>, ApiError> {
    let Some(text) = tx.get_private(key)? else {
        return Ok(None);
    };
    let malformed = || {
        error(
            ErrorCode::InvalidStateFile,
            "invalid held-out partition record",
        )
    };
    let record = parse_strict(&text).map_err(|_| malformed())?;
    if record.get("binding") != Some(binding) {
        return Err(malformed());
    }
    let ids = record
        .get("held_out_ids")
        .and_then(Json::as_array)
        .ok_or_else(malformed)?;
    let mut held_out = BTreeSet::new();
    for id in ids {
        let id = id.as_str().ok_or_else(malformed)?;
        let canonical_next = held_out
            .last()
            .is_none_or(|last: &String| last.as_str() < id);
        if !canonical_next
            || eligible_ids
                .binary_search_by(|e| e.as_str().cmp(id))
                .is_err()
        {
            return Err(malformed());
        }
        held_out.insert(id.to_owned());
    }
    if held_out.len() as u64 != k {
        return Err(malformed());
    }
    Ok(Some(held_out))
}

/// Reuse the partition persisted for these bound inputs, or draw and persist it first.
fn held_out_partition(
    tx: &mut dyn StoreTransaction,
    unit: &str,
    policy: Option<&str>,
    contract: Option<&str>,
    baseline: Option<&str>,
    eligible_ids: &[String],
    k: u64,
) -> Result<BTreeSet<String>, ApiError> {
    let (key, binding) = partition_binding(unit, policy, contract, baseline, eligible_ids);
    if let Some(ids) = read_partition(tx, key.clone(), &binding, eligible_ids, k)? {
        return Ok(ids);
    }
    let ids = sample_held_out(tx, eligible_ids, k as usize)?;
    let record = json!({"binding": binding, "held_out_ids": ids});
    tx.put_private(
        key,
        canonical_json(&record).expect("partition record is canonicalizable"),
    )?;
    Ok(ids.into_iter().collect())
}

fn build_arm_plans(
    plan_points: &[PlannedPoint],
    held_out_ids: &BTreeSet<String>,
    commitment: Option<&str>,
) -> (String, Option<String>) {
    let point_json = |p: &PlannedPoint| {
        json!({
            "scenario_id": p.scenario_id,
            "point": p.point,
            "components": p.components,
        })
    };
    let Some(commitment) = commitment else {
        let plan = json!({
            "arms": [{
                "kind": "visible",
                "points": plan_points.iter().map(point_json).collect::<Vec<_>>(),
            }]
        });
        return (
            canonical_json(&plan).expect("plan is canonicalizable"),
            None,
        );
    };
    let mut visible_points = Vec::new();
    let mut held_out_points = Vec::new();
    for point in plan_points {
        if held_out_ids.contains(&point.scenario_id) {
            held_out_points.push(point_json(point));
        } else {
            visible_points.push(point_json(point));
        }
    }
    let held_out_count = held_out_points.len();
    let full_plan = json!({
        "arms": [
            {"kind": "visible", "points": visible_points},
            {"kind": "held-out", "points": held_out_points},
        ]
    });
    let public_plan = json!({
        "arms": [
            {"kind": "visible", "points": visible_points},
            {"kind": "held-out", "commitment": commitment, "count": held_out_count},
        ]
    });
    (
        canonical_json(&public_plan).expect("public plan is canonicalizable"),
        Some(canonical_json(&full_plan).expect("full plan is canonicalizable")),
    )
}

impl Kernel {
    pub(super) fn compare_arm(
        &self,
        plan: Vec<PlannedPoint>,
        contract: &Contract,
        reply: Option<ExecutionReply>,
        arm_kind: &str,
        omit_rule: impl Fn(&Rule) -> bool,
    ) -> CompareReport {
        let mut report = self.comparator.compare(CompareRequest {
            plan,
            contract: contract.clone(),
            reply,
        });
        report.arm_kind = arm_kind.to_owned();
        let omit: BTreeSet<&str> = contract
            .rules
            .iter()
            .filter(|rule| omit_rule(rule))
            .map(|rule| rule.id.as_str())
            .collect();
        report.unapplied.retain(|id| !omit.contains(id.as_str()));
        report
    }

    pub(super) fn compare_arms(
        &self,
        plan: Vec<PlannedPoint>,
        contract: &Contract,
        reply: Option<ExecutionReply>,
        held_out_ids: &BTreeSet<String>,
    ) -> (CompareReport, CompareReport) {
        let mut visible_plan = Vec::new();
        let mut held_out_plan = Vec::new();
        for point in plan {
            if held_out_ids.contains(&point.scenario_id) {
                held_out_plan.push(point);
            } else {
                visible_plan.push(point);
            }
        }
        let (visible_reply, held_out_reply) = match reply {
            Some(reply) => {
                let (v, h) = split_reply(reply, held_out_ids);
                (Some(v), Some(h))
            }
            None => (None, None),
        };
        let mut visible_report =
            self.compare_arm(visible_plan, contract, visible_reply, "visible", |rule| {
                rule.scenario
                    .as_ref()
                    .is_some_and(|id| held_out_ids.contains(id))
            });
        visible_report
            .warnings
            .retain(|warning| !held_out_ids.iter().any(|id| warning.contains(id.as_str())));
        let held_out_report = self.compare_arm(
            held_out_plan,
            contract,
            held_out_reply,
            "held-out",
            |rule| {
                rule.scenario
                    .as_ref()
                    .is_some_and(|id| !held_out_ids.contains(id))
            },
        );
        (visible_report, held_out_report)
    }
}

pub(super) fn split_reply(
    reply: ExecutionReply,
    held_out_ids: &BTreeSet<String>,
) -> (ExecutionReply, ExecutionReply) {
    let mut visible = ExecutionReply::default();
    let mut held_out = ExecutionReply::default();
    for obs in reply.observations {
        if held_out_ids.contains(&obs.scenario_id) {
            held_out.observations.push(obs);
        } else {
            visible.observations.push(obs);
        }
    }
    for failure in reply.failures {
        if held_out_ids.contains(&failure.scenario_id) {
            held_out.failures.push(failure);
        } else {
            visible.failures.push(failure);
        }
    }
    (visible, held_out)
}

fn canonicalize_observation(value: &mut Json) -> Result<(), String> {
    *value = canonical_observation(value)?;
    Ok(())
}

fn canonicalize_report_arms(arms: &mut Json) -> Result<(), String> {
    let arms = arms.as_array_mut().ok_or("expected an array")?;
    for arm in arms {
        let members = arm.as_object_mut().ok_or("expected an object")?;
        for (key, value) in members {
            if key == "points" {
                let points = value.as_array_mut().ok_or("expected an array")?;
                for point in points {
                    let point_members = point.as_object_mut().ok_or("expected an object")?;
                    for (pkey, pvalue) in point_members {
                        match pkey.as_str() {
                            "baseline" | "port" => canonicalize_observation(pvalue)?,
                            "outcomes" => {
                                let outcomes = pvalue.as_array_mut().ok_or("expected an array")?;
                                for outcome in outcomes {
                                    let outcome_members =
                                        outcome.as_object_mut().ok_or("expected an object")?;
                                    for (okey, ovalue) in outcome_members {
                                        if okey == "expectation" {
                                            canonicalize_observation(ovalue)?;
                                        } else {
                                            validate_plain(ovalue)?;
                                        }
                                    }
                                }
                            }
                            _ => validate_plain(pvalue)?,
                        }
                    }
                }
            } else {
                validate_plain(value)?;
            }
        }
    }
    Ok(())
}

pub(super) fn original_observations(report: &str) -> Result<Option<String>, String> {
    let mut report_json = parse_strict(report).map_err(|err| err.to_string())?;
    let members = report_json.as_object_mut().ok_or("expected an object")?;
    for (key, value) in members {
        if key == "arms" {
            canonicalize_report_arms(value)?;
        } else {
            validate_plain(value)?;
        }
    }
    let canonical = canonical_json(&report_json)?;
    if canonical != report {
        return Err("gate report is not canonical".into());
    }
    report_json
        .get("original_observations")
        .map(|value| {
            value
                .as_str()
                .filter(|address| is_digest(address))
                .map(str::to_owned)
                .ok_or_else(|| "invalid original observations digest".to_owned())
        })
        .transpose()
}

fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(super) fn record_text(
    reply: &mut ExecutionReply,
) -> Result<String, ata_types::value::DecodeError> {
    let mut text = String::from("[");
    for (index, record) in reply.observations.iter_mut().enumerate() {
        if index != 0 {
            text.push(',');
        }
        text.push_str(&record.take_received_canonical()?);
    }
    text.push(']');
    Ok(text)
}

pub(super) fn record_texts(
    reply: &mut ExecutionReply,
    held_out_ids: &BTreeSet<String>,
) -> Result<(String, String), ata_types::value::DecodeError> {
    let mut full = String::from("[");
    let mut public = String::from("[");
    let mut first_public = true;
    for (index, record) in reply.observations.iter_mut().enumerate() {
        let is_held_out = held_out_ids.contains(&record.scenario_id);
        let canonical = record.take_received_canonical()?;
        if index != 0 {
            full.push(',');
        }
        full.push_str(&canonical);
        if !is_held_out {
            if !first_public {
                public.push(',');
            }
            first_public = false;
            public.push_str(&canonical);
        }
    }
    full.push(']');
    public.push(']');
    Ok((full, public))
}

fn filter_replay_records(text: &str, held_out_ids: &BTreeSet<String>) -> Result<String, String> {
    let (_, filtered) = canonicalize_replay_records(text, Some(held_out_ids))?;
    Ok(filtered)
}

pub(super) fn validate_replay_records(text: &str) -> Result<(), String> {
    let (canonical, _) = canonicalize_replay_records(text, None)?;
    if canonical != text {
        return Err("replay records are not canonical".into());
    }
    Ok(())
}

fn canonicalize_replay_records(
    text: &str,
    held_out_ids: Option<&BTreeSet<String>>,
) -> Result<(String, String), String> {
    let json = parse_strict(text).map_err(|err| err.to_string())?;
    let records = json.as_array().ok_or("replay records must be an array")?;
    let mut canonical = String::from("[");
    let mut filtered = String::from("[");
    let mut first_filtered = true;
    for (index, record) in records.iter().enumerate() {
        let decoded = match record.get("schema") {
            // The host vetted any prototype schema alias on receipt.
            Some(schema) => PointObservation::from_json_with_schema(
                record,
                schema.as_str().ok_or("record schema must be a string")?,
            ),
            None => PointObservation::from_json(record, false),
        };
        let mut decoded = decoded.map_err(|err| err.to_string())?;
        let is_held_out = held_out_ids.is_some_and(|ids| ids.contains(&decoded.scenario_id));
        let entry = decoded
            .take_received_canonical()
            .map_err(|err| err.to_string())?;
        if index != 0 {
            canonical.push(',');
        }
        canonical.push_str(&entry);
        if held_out_ids.is_some() && !is_held_out {
            if !first_filtered {
                filtered.push(',');
            }
            first_filtered = false;
            filtered.push_str(&entry);
        }
    }
    canonical.push(']');
    filtered.push(']');
    Ok((canonical, filtered))
}

fn serde_json_map() -> ata_types::json::serde_json::Map<String, Json> {
    ata_types::json::serde_json::Map::new()
}
