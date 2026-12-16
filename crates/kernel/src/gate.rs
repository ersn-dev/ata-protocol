use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{
    ApiError, CopyScanReport, CopyScanStatus, ErrorCode, ExecutionIsolation, GateEnvironment,
    GateOptions, ToolProvenance,
};
use ata_types::baseline::BaselineSet;
use ata_types::compare::{CompareReport, CompareRequest, ComparisonInForce, PlannedPoint};
use ata_types::confidence::IndependenceSummary;
use ata_types::contract::{Contract, Rule};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
    validate_plain,
};
use ata_types::policy::{
    CheckPolicy, CheckScenarios, CheckersSource, DefaultsProvenance, DefaultsSource,
    VerificationMode,
};
use ata_types::scenario::{
    ExecutionReply, PointObservation, Scenario, canonical_observation, is_name,
};
use ata_types::sealed::{BaselineKind, RevealedBatch, SealedEntry};
use ata_types::sides::{
    CheckerRequest, ComponentIdentity, DiscoveredUnit, EvidenceItem, EvidenceStatus,
};
use ata_types::state::{GateEvent, StagedObject, StoreTransaction};

use crate::context::{Context, merge_baseline, sealed_pool_key};
use crate::plan::{
    combined_plan, combined_scenarios, sealed_entries_plan, stamp_baseline_kinds,
    validate_contract_for_unit,
};
use crate::{EVIDENCE_SCHEMA, Kernel, error, side_failure};

impl Kernel {
    pub(super) fn gate_checks(
        &mut self,
        discovered: &DiscoveredUnit,
        ctx: &mut Context,
        attempt: &mut Attempt,
        options: &GateOptions,
    ) {
        let unit = discovered.id.as_str();
        let (contract, source, contract_defaults_source) = match ctx.active_contract(
            unit,
            self.target.default_compare(&discovered.source),
            self.target.default_may_differ(&discovered.source),
        ) {
            Ok(active) => active,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(err.to_string());
            }
        };
        attempt.defaults.contract = contract_defaults_source;
        attempt.comparison_in_force = ComparisonInForce {
            settings: contract.compare,
            source,
        };
        attempt.event.contract_digest = contract.digest();
        let policy = match ctx.active_policy(unit) {
            Ok(policy) => policy,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(err.to_string());
            }
        };
        let tool_policy = self.target.default_policy(&discovered.source);
        attempt.defaults.policy = if !policy.is_implicit() {
            DefaultsSource::Approved
        } else if tool_policy.as_ref().is_some_and(|p| !p.is_empty()) {
            DefaultsSource::Tool
        } else {
            DefaultsSource::Default
        };
        let tool_checkers = match self.target.default_checkers() {
            Ok(specs) => specs,
            Err(err) => {
                attempt.checks.bindings = "fail";
                return attempt.reason(side_failure("target.default_checkers", err).to_string());
            }
        };
        let effective_hidden_count = if !policy.is_implicit() {
            policy.hidden_count
        } else {
            tool_policy
                .as_ref()
                .and_then(|p| p.hidden_count)
                .unwrap_or(0)
        };
        let (mut effective_checks, checkers_source) =
            resolve_effective_checks(&tool_checkers, &policy, options.mode);
        attempt.defaults.checkers = checkers_source;
        attempt.event.policy_digest = policy.digest();
        if policy.environment == Some(GateEnvironment::Separate)
            && options.env != GateEnvironment::Separate
        {
            attempt.checks.bindings = "fail";
            return attempt.reason("gate policy requires --env separate");
        }
        if options.env == GateEnvironment::Separate && !options.original_present_paths.is_empty() {
            attempt.checks.bindings = "fail";
            return attempt.reason(format!(
                "original sources are present in separate gate environment: {}",
                options.original_present_paths.join(", ")
            ));
        }
        let baseline = match ctx.ledger.record(unit) {
            Some((_, baseline_digest)) => match ctx.baseline_set(baseline_digest) {
                Ok(set) => {
                    attempt.event.baseline_digest = Some(baseline_digest.to_owned());
                    Some((set, baseline_digest.to_owned()))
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
                attempt.reason("no trusted baseline for this unit");
                return;
            }
        };
        let (b0, b0_digest, revealed, effective_baseline, mut sealed_pool) = match baseline {
            Some((b0, b0_digest)) => {
                let revealed = match ctx.revealed_entries(unit, &b0_digest) {
                    Ok(entries) => entries,
                    Err(err) => {
                        attempt.checks.bindings = "fail";
                        return attempt.reason(err.to_string());
                    }
                };
                let pool = match ctx.sealed_pool(unit, &b0_digest) {
                    Ok(pool) => pool,
                    Err(err) => {
                        attempt.checks.bindings = "fail";
                        return attempt.reason(err.to_string());
                    }
                };
                attempt.sealed_remaining = pool.unspent.len() as u64;
                let effective = merge_baseline(&b0, &revealed);
                (
                    Some(b0),
                    Some(b0_digest),
                    revealed,
                    Some(effective),
                    Some(pool),
                )
            }
            None => (None, None, Vec::new(), None, None),
        };
        if let Err(err) = validate_contract_for_unit(&contract, effective_baseline.as_ref()) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let scenarios = combined_scenarios(effective_baseline.as_ref(), &contract);
        if let Err(err) = self.check_observations(&scenarios) {
            attempt.checks.bindings = "fail";
            return attempt.reason(err.to_string());
        }
        let original_revision = if let Some(baseline) = &b0 {
            if let Some(baseline_source) = &baseline.source
                && baseline_source != &discovered.source
            {
                attempt.checks.bindings = "fail";
                return attempt.reason(format!(
                    "stale baseline: unit source changed from {:?} to {:?}",
                    baseline_source, discovered.source
                ));
            }
            let b0_digest_str = b0_digest.as_deref().expect("b0 has digest");
            if options.env == GateEnvironment::Separate {
                let Some((_, reproduce)) = ctx.ledger.reproduce_event(unit) else {
                    attempt.checks.bindings = "fail";
                    return attempt.reason(
                        "separate gate requires a trusted reproduce event matching the current baseline and original revision",
                    );
                };
                if reproduce.baseline_digest != b0_digest_str
                    || reproduce.original_revision != baseline.revision
                {
                    attempt.checks.bindings = "fail";
                    return attempt.reason(
                        "separate gate requires a trusted reproduce event matching the current baseline and original revision",
                    );
                }
                let obs_text = match ctx.object(&reproduce.original_observations_digest) {
                    Ok(text) => text,
                    Err(err) => {
                        attempt.checks.bindings = "fail";
                        return attempt.reason(err.to_string());
                    }
                };
                if let Err(err) = validate_replay_records(&obs_text) {
                    attempt.checks.bindings = "fail";
                    return attempt
                        .reason(format!("invalid stored original replay records: {err}"));
                }
                attempt.event.original_revision = Some(reproduce.original_revision.clone());
                attempt.original_observations = Some(obs_text);
                attempt.checks.bindings = "pass";
                attempt.checks.baseline_reproduction = "pass";
                Some(reproduce.original_revision.clone())
            } else {
                let original_revision = match self
                    .original
                    .revision(unit.to_owned(), discovered.source.clone())
                {
                    Ok(revision) => revision,
                    Err(err) => {
                        return attempt.reason(side_failure("original.revision", err).to_string());
                    }
                };
                attempt.event.original_revision = Some(original_revision.clone());
                if original_revision != baseline.revision {
                    attempt.checks.bindings = "fail";
                    return attempt.reason("stale original revision");
                }
                attempt.checks.bindings = "pass";

                let reusable_reproduce =
                    ctx.ledger.reproduce_event(unit).and_then(|(rep_seq, rep)| {
                        (rep.baseline_digest == b0_digest_str
                            && rep.original_revision == baseline.revision
                            && (revealed.is_empty()
                                || !ctx.ledger.has_revealed_after(unit, b0_digest_str, rep_seq)))
                        .then_some(rep)
                    });
                if let Some(reproduce) = reusable_reproduce {
                    let obs_text = match ctx.object(&reproduce.original_observations_digest) {
                        Ok(text) => text,
                        Err(err) => {
                            attempt.checks.baseline_reproduction = "fail";
                            return attempt.reason(err.to_string());
                        }
                    };
                    if let Err(err) = validate_replay_records(&obs_text) {
                        attempt.checks.baseline_reproduction = "fail";
                        return attempt
                            .reason(format!("invalid stored original replay records: {err}"));
                    }
                    attempt.original_observations = Some(obs_text);
                    attempt.checks.baseline_reproduction = "pass";
                } else {
                    // Bind the same original inputs; only approved exclusions relax observation equality.
                    let mut sets = match self.record_original(
                        vec![discovered.clone()],
                        Some(&mut attempt.original_observations),
                    ) {
                        Ok(sets) => sets,
                        Err(err) => {
                            attempt.checks.baseline_reproduction = "fail";
                            return attempt.reason(err.to_string());
                        }
                    };
                    let original = sets.pop().expect("one recording for one unit");
                    if original.unit != baseline.unit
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
                        return attempt
                            .reason("original recording does not reproduce the baseline");
                    }
                    let reproduced = self.comparator.reproduce(CompareRequest {
                        plan: crate::plan::baseline_plan(baseline),
                        contract: contract.clone(),
                        reply: Some(ExecutionReply {
                            observations: original.observations,
                            failures: Vec::new(),
                        }),
                    });
                    if !reproduced.complete() || !reproduced.no_mismatch() {
                        attempt.checks.baseline_reproduction = "fail";
                        attempt.warnings = reproduced.warnings;
                        return attempt
                            .reason("original recording does not reproduce the baseline");
                    }
                    // Reproduce any previously revealed entries whose baseline_kind is Reproduced.
                    let revealed_reproduced: Vec<SealedEntry> = revealed
                        .iter()
                        .filter(|entry| entry.baseline_kind == BaselineKind::Reproduced)
                        .cloned()
                        .collect();
                    if !revealed_reproduced.is_empty() {
                        let rev_scenarios: Vec<Scenario> = revealed_reproduced
                            .iter()
                            .map(|entry| entry.scenario.clone())
                            .collect();
                        let (rev, mut reply) = match self.original.run_scenarios(
                            unit.to_owned(),
                            discovered.source.clone(),
                            rev_scenarios,
                        ) {
                            Ok(res) => res,
                            Err(err) => {
                                attempt.checks.baseline_reproduction = "fail";
                                return attempt.reason(
                                    side_failure("original.run_scenarios", err).to_string(),
                                );
                            }
                        };
                        if rev != baseline.revision {
                            attempt.checks.baseline_reproduction = "fail";
                            return attempt
                                .reason("original revision changed during baseline reproduction");
                        }
                        if let Err(err) = reply
                            .observations
                            .iter_mut()
                            .try_for_each(|record| record.take_received_canonical().map(drop))
                        {
                            attempt.checks.baseline_reproduction = "fail";
                            return attempt
                                .reason(format!("invalid original replay record: {err}"));
                        }
                        let reproduced_rev = self.comparator.reproduce(CompareRequest {
                            plan: sealed_entries_plan(&revealed_reproduced),
                            contract: contract.clone(),
                            reply: Some(reply),
                        });
                        if !reproduced_rev.complete() || !reproduced_rev.no_mismatch() {
                            attempt.checks.baseline_reproduction = "fail";
                            attempt.warnings.extend(reproduced_rev.warnings);
                            return attempt.reason(
                                "original recording does not reproduce revealed baseline scenarios",
                            );
                        }
                    }
                    attempt.checks.baseline_reproduction = "pass";
                }
                Some(original_revision)
            }
        } else {
            attempt.checks.bindings = "pass";
            attempt.checks.baseline_reproduction = "not-applicable";
            None
        };

        // Static hidden_count partition draws strictly over B0 + contract scenarios, never over
        // revealed sealed scenarios, so revealing a batch never triggers a re-draw.
        let static_scenarios = combined_scenarios(b0.as_ref(), &contract);
        let static_eligible_ids = eligible_ids(&static_scenarios);
        let phase1_eligible_ids = eligible_ids(&scenarios);
        let phase1_eligible_set: BTreeSet<&str> =
            phase1_eligible_ids.iter().map(String::as_str).collect();
        for (check_id, spec) in &effective_checks {
            if let CheckScenarios::Explicit(ids) = &spec.scenarios
                && let Some(missing) = ids
                    .iter()
                    .find(|id| !phase1_eligible_set.contains(id.as_str()))
            {
                attempt.checks.bindings = "fail";
                return attempt.reason(format!(
                    "check {check_id:?} references scenario {missing} which is not eligible in this unit"
                ));
            }
        }
        if effective_hidden_count > static_eligible_ids.len() as u64 {
            attempt.checks.bindings = "fail";
            return attempt.reason(format!(
                "gate policy requires {} hidden scenarios, but only {} are eligible",
                effective_hidden_count,
                static_eligible_ids.len()
            ));
        }

        if effective_hidden_count > 0 {
            let hidden = match hidden_partition(
                ctx.tx.as_mut(),
                unit,
                attempt.event.policy_digest.as_deref(),
                attempt.event.contract_digest.as_deref(),
                attempt.event.baseline_digest.as_deref(),
                &static_eligible_ids,
                effective_hidden_count,
            ) {
                Ok(ids) => ids,
                Err(err) => {
                    attempt.checks.bindings = "fail";
                    return attempt.reason(err.to_string());
                }
            };
            let commitment = digest(
                canonical_json(&json!(hidden)).expect("hidden ids array is canonicalizable"),
            );
            attempt.hidden_ids = hidden;
            attempt.hidden_commitment = Some(commitment);
            attempt.hidden_status = "not-run";
            attempt.full_original_observations = attempt.original_observations.clone();
            if let Some(full_original) = attempt.full_original_observations.as_deref() {
                match filter_replay_records(full_original, &attempt.hidden_ids) {
                    Ok(public_original) => attempt.original_observations = Some(public_original),
                    Err(err) => {
                        attempt.checks.bindings = "fail";
                        return attempt.reason(err);
                    }
                }
            }
        }

        let plan_points = combined_plan(effective_baseline.as_ref(), &contract);
        let (public_plan, full_plan) = build_arm_plans(
            &plan_points,
            &attempt.hidden_ids,
            attempt.hidden_commitment.as_deref(),
        );
        attempt.plan = Some(public_plan);
        attempt.full_plan = full_plan;

        let revision = match self.target.prepare(unit.to_owned()) {
            Ok(revision) => revision,
            Err(err) => {
                // The plan is frozen: report every planned point as not-run.
                if attempt.hidden_commitment.is_some() {
                    let (mut visible_report, hidden_report) =
                        self.compare_arms(plan_points, &contract, None, &attempt.hidden_ids);
                    stamp_baseline_kinds(&mut visible_report, &revealed);
                    attempt.report = Some(visible_report);
                    attempt.hidden_report = Some(hidden_report);
                    attempt.hidden_reason = Some("hidden arm was not run".into());
                } else {
                    let mut visible_report = self.comparator.compare(CompareRequest {
                        plan: plan_points,
                        contract: contract.clone(),
                        reply: None,
                    });
                    stamp_baseline_kinds(&mut visible_report, &revealed);
                    attempt.report = Some(visible_report);
                }
                self.run_configured_checks(
                    unit,
                    "",
                    &effective_checks,
                    &phase1_eligible_ids,
                    false,
                    attempt,
                );
                return attempt.reason(side_failure("target.prepare", err).to_string());
            }
        };
        attempt.event.target_revision = Some(revision.clone());
        // Refresh default checker bounds now that prepare() has resolved whether a target_artifact exists.
        if let Ok(refreshed_checkers) = self.target.default_checkers() {
            let (refreshed, _) =
                resolve_effective_checks(&refreshed_checkers, &policy, options.mode);
            effective_checks = refreshed;
        }
        let crate::ReplayOutcome {
            status: run,
            full_records,
            public_records,
            mut visible_report,
            hidden_report,
        } = self.replay(
            unit,
            revision.clone(),
            &scenarios,
            effective_baseline.as_ref(),
            contract.clone(),
            true,
            &attempt.hidden_ids,
        );
        stamp_baseline_kinds(&mut visible_report, &revealed);
        attempt.full_observations = if attempt.hidden_commitment.is_some() {
            Some(full_records.unwrap_or_else(|| "[]".into()))
        } else {
            None
        };
        attempt.observations = Some(public_records.unwrap_or_else(|| "[]".into()));
        let reached = run.is_ok();
        if let Err(err) = run {
            if attempt.hidden_ids.is_empty() {
                attempt.reason(err);
            } else {
                attempt.reason_split("target.run failed", err);
            }
        }
        attempt.errors_checked_by_kind_only = crate::count_errors_checked_by_kind_only(
            &visible_report,
            effective_baseline.as_ref(),
            contract.compare,
        ) + hidden_report.as_ref().map_or(0, |hidden| {
            crate::count_errors_checked_by_kind_only(
                hidden,
                effective_baseline.as_ref(),
                contract.compare,
            )
        });

        if let Some(hidden_report) = hidden_report {
            attempt.hidden_status = if reached { "used" } else { "not-run" };
            let visible_complete = visible_report.complete();
            let hidden_complete = hidden_report.complete();
            let visible_no_mismatch = visible_report.no_mismatch();
            let hidden_no_mismatch = hidden_report.no_mismatch();
            let total_assertions = visible_report.assertions() + hidden_report.assertions();

            if visible_complete && hidden_complete {
                attempt.checks.completeness = "pass";
            } else {
                attempt.checks.completeness = "fail";
                if !visible_complete {
                    attempt.reason(
                        "target observations are incomplete: missing, unexpected or unusable records",
                    );
                }
                if !hidden_complete {
                    attempt.reason("hidden observations are incomplete");
                }
            }
            attempt.checks.comparison = if !(visible_no_mismatch && hidden_no_mismatch) {
                "fail"
            } else if reached {
                "pass"
            } else {
                "not-run"
            };
            if !visible_no_mismatch {
                attempt.reason("mismatches outside the approved contract");
            }
            if !hidden_no_mismatch {
                attempt.reason("hidden arm failed comparison");
            }
            if total_assertions == 0 {
                attempt.reason("the report evaluates no behavioral assertion");
            }
            attempt.hidden_reason = if !reached {
                Some("hidden arm was not run".into())
            } else if !hidden_complete {
                Some("hidden observations are incomplete".into())
            } else if !hidden_no_mismatch {
                Some("hidden arm failed comparison".into())
            } else {
                None
            };
            attempt.report = Some(visible_report);
            attempt.hidden_report = Some(hidden_report);
        } else {
            if visible_report.complete() {
                attempt.checks.completeness = "pass";
            } else {
                attempt.checks.completeness = "fail";
                attempt.reason(
                    "target observations are incomplete: missing, unexpected or unusable records",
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

        self.run_configured_checks(
            unit,
            &revision,
            &effective_checks,
            &phase1_eligible_ids,
            true,
            attempt,
        );
        if let Some(scan) = &options.copy_scan
            && let Some(reason) = copy_scan_failure_reason(scan)
        {
            attempt.reason(reason);
        }
        if !attempt.reasons().is_empty() {
            return;
        }

        // Phase 2: draw and execute unspent sealed scenarios (only when Phase 1 passed and B0 exists).
        if let (Some(b0_digest), Some(pool)) = (b0_digest.as_deref(), sealed_pool.as_mut()) {
            let tool_sealed = tool_policy.as_ref().and_then(|p| p.sealed);
            let base_size = policy
                .sealed
                .map(|s| s.batch_size)
                .or_else(|| tool_sealed.and_then(|s| s.batch_size))
                .unwrap_or(10);
            let draw_count: usize = match options.mode {
                VerificationMode::Default => match policy.sealed {
                    Some(s) if s.batch_size == 0 => {
                        attempt.sealed_status = "not-run";
                        attempt.sealed_batch_size = 0;
                        attempt.sealed_remaining = pool.unspent.len() as u64;
                        0
                    }
                    Some(s) => {
                        if (pool.unspent.len() as u64) < s.batch_size {
                            attempt.sealed_status = "unavailable";
                            attempt.sealed_reason =
                                Some("insufficient unspent sealed scenarios".into());
                            attempt.sealed_batch_size = 0;
                            attempt.sealed_remaining = pool.unspent.len() as u64;
                            attempt.reason("insufficient unspent sealed scenarios");
                            return;
                        }
                        s.batch_size as usize
                    }
                    None if tool_sealed.and_then(|s| s.batch_size) == Some(0) => {
                        attempt.sealed_status = "not-run";
                        attempt.sealed_batch_size = 0;
                        attempt.sealed_remaining = pool.unspent.len() as u64;
                        0
                    }
                    None => {
                        if pool.unspent.is_empty() {
                            attempt.sealed_status = "unavailable";
                            attempt.sealed_reason = Some("no unspent sealed scenarios".into());
                            attempt.sealed_batch_size = 0;
                            attempt.sealed_remaining = 0;
                            0
                        } else {
                            pool.unspent.len().min(base_size as usize)
                        }
                    }
                },
                VerificationMode::Strict => {
                    let strict_target = tool_sealed
                        .and_then(|s| s.strict_batch_size)
                        .unwrap_or_else(|| base_size.saturating_mul(2).max(20));
                    let effective_target = policy
                        .sealed
                        .map_or(strict_target, |s| strict_target.max(s.batch_size));
                    if let Some(s) = policy.sealed
                        && s.batch_size > 0
                        && (pool.unspent.len() as u64) < s.batch_size
                    {
                        attempt.sealed_status = "unavailable";
                        attempt.sealed_reason =
                            Some("insufficient unspent sealed scenarios".into());
                        attempt.sealed_batch_size = 0;
                        attempt.sealed_remaining = pool.unspent.len() as u64;
                        attempt.reason("insufficient unspent sealed scenarios");
                        return;
                    }
                    if effective_target == 0 {
                        attempt.sealed_status = "not-run";
                        attempt.sealed_batch_size = 0;
                        attempt.sealed_remaining = pool.unspent.len() as u64;
                        0
                    } else if pool.unspent.is_empty() {
                        attempt.sealed_status = "unavailable";
                        attempt.sealed_reason = Some("no unspent sealed scenarios".into());
                        attempt.sealed_batch_size = 0;
                        attempt.sealed_remaining = 0;
                        0
                    } else {
                        pool.unspent.len().min(effective_target as usize)
                    }
                }
            };

            if draw_count > 0 {
                let drawn: Vec<SealedEntry> = pool.unspent.drain(..draw_count).collect();
                let drawn_ids: BTreeSet<String> = drawn
                    .iter()
                    .map(|entry| entry.scenario.scenario_id.clone())
                    .collect();
                for id in &drawn_ids {
                    pool.spent_ids.insert(id.clone());
                }
                let drawn_scenarios: Vec<Scenario> =
                    drawn.iter().map(|entry| entry.scenario.clone()).collect();
                let sealed_plan = sealed_entries_plan(&drawn);
                let run_result =
                    self.target
                        .run(unit.to_owned(), revision.clone(), drawn_scenarios);
                let (run_err, reply) = match run_result {
                    Ok(mut reply) => {
                        match reply
                            .observations
                            .iter_mut()
                            .try_for_each(|record| record.take_received_canonical().map(drop))
                        {
                            Ok(()) => (None, Some(reply)),
                            Err(err) => {
                                (Some(format!("invalid target replay record: {err}")), None)
                            }
                        }
                    }
                    Err(err) => (Some(format!("target.run: {}", err.message)), None),
                };
                let mut sealed_report =
                    self.compare_arm(sealed_plan, &contract, reply, "sealed", |rule| {
                        rule.scenario
                            .as_ref()
                            .is_some_and(|id| !drawn_ids.contains(id))
                    });
                stamp_baseline_kinds(&mut sealed_report, &drawn);
                let drawn_baseline = BaselineSet {
                    unit: unit.to_owned(),
                    source: Some(discovered.source.clone()),
                    revision: original_revision.clone().unwrap_or_default(),
                    scenarios: drawn.iter().map(|e| e.scenario.clone()).collect(),
                    observations: drawn
                        .iter()
                        .flat_map(|e| e.observations.iter().cloned())
                        .collect(),
                };
                attempt.errors_checked_by_kind_only += crate::count_errors_checked_by_kind_only(
                    &sealed_report,
                    Some(&drawn_baseline),
                    contract.compare,
                );
                let batch = RevealedBatch {
                    unit: unit.to_owned(),
                    baseline_digest: b0_digest.to_owned(),
                    entries: drawn,
                };
                let batch_text = batch.to_canonical();
                let batch_digest = digest(&batch_text);
                if let Err(err) = ctx
                    .tx
                    .put_private(sealed_pool_key(unit, b0_digest), pool.to_canonical())
                {
                    attempt.sealed_status = "fail";
                    attempt.sealed_reason = Some(err.to_string());
                    attempt.reason(err.to_string());
                    return;
                }
                attempt.revealed_batch = Some((batch_digest.clone(), batch_text));
                attempt.event.revealed_digest = Some(batch_digest.clone());
                attempt.sealed_batch_size = draw_count as u64;
                attempt.sealed_remaining = pool.unspent.len() as u64;
                attempt.sealed_revealed_digest = Some(batch_digest);

                if let Some(err) = run_err {
                    attempt.sealed_status = "fail";
                    attempt.sealed_reason = Some(err.clone());
                    attempt.reason(format!("sealed arm failed: {err}"));
                } else if !sealed_report.complete() {
                    attempt.sealed_status = "fail";
                    attempt.sealed_reason = Some("sealed observations are incomplete".into());
                    attempt.checks.completeness = "fail";
                    attempt.reason("sealed observations are incomplete");
                } else if !sealed_report.no_mismatch() {
                    attempt.sealed_status = "fail";
                    attempt.sealed_reason = Some("sealed arm failed comparison".into());
                    attempt.checks.comparison = "fail";
                    attempt.reason("sealed arm failed comparison");
                } else {
                    attempt.sealed_status = "pass";
                }
                attempt.sealed_report = Some(sealed_report);
            }
        }

        if !attempt.reasons().is_empty() {
            return;
        }
        if options.env == GateEnvironment::Local
            && let Some(original_revision) = original_revision
        {
            match self
                .original
                .revision(unit.to_owned(), discovered.source.clone())
            {
                Ok(after) if after == original_revision => {}
                Ok(_) => attempt.reason("original revision changed during gate"),
                Err(err) => attempt.reason(side_failure("original.revision", err).to_string()),
            }
        }
        // No target revision probe here: `run` and `run_check` already fail when the target
        // revision differs from `revision` after they execute.
    }

    fn run_configured_checks(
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

fn copy_scan_failure_reason(scan: &CopyScanReport) -> Option<String> {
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
    source: String,
    tool: ToolProvenance,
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
    hidden_report: Option<CompareReport>,
    hidden_reason: Option<String>,
    hidden_ids: BTreeSet<String>,
    hidden_commitment: Option<String>,
    hidden_status: &'static str,
    sealed_report: Option<CompareReport>,
    sealed_status: &'static str,
    sealed_reason: Option<String>,
    sealed_batch_size: u64,
    sealed_remaining: u64,
    sealed_revealed_digest: Option<String>,
    revealed_batch: Option<(String, String)>,
    public_items: Vec<EvidenceItem>,
    full_items: Vec<EvidenceItem>,
    full_reasons: Vec<String>,
    comparison_in_force: ComparisonInForce,
    errors_checked_by_kind_only: u64,
    mode: VerificationMode,
    defaults: DefaultsProvenance,
    isolation: ExecutionIsolation,
    copy_scan: Option<CopyScanReport>,
}

/// Sealed outputs of a completed gate attempt.
pub(super) struct FinishedAttempt {
    pub(super) event: GateEvent,
    pub(super) objects: Vec<StagedObject>,
    pub(super) report: Option<CompareReport>,
    pub(super) private_bundle: Option<String>,
    pub(super) comparison_in_force: ComparisonInForce,
    pub(super) errors_checked_by_kind_only: u64,
    pub(super) independence: IndependenceSummary,
    pub(super) defaults: DefaultsProvenance,
}

impl Attempt {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        event: GateEvent,
        source: String,
        tool: ToolProvenance,
        contract_state: Json,
        comparison_in_force: ComparisonInForce,
        mode: VerificationMode,
        isolation: ExecutionIsolation,
        copy_scan: Option<CopyScanReport>,
    ) -> Self {
        Self {
            event,
            source,
            tool,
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
            hidden_report: None,
            hidden_reason: None,
            hidden_ids: BTreeSet::new(),
            hidden_commitment: None,
            hidden_status: "not-run",
            sealed_report: None,
            sealed_status: "not-run",
            sealed_reason: None,
            sealed_batch_size: 0,
            sealed_remaining: 0,
            sealed_revealed_digest: None,
            revealed_batch: None,
            public_items: Vec::new(),
            full_items: Vec::new(),
            full_reasons: Vec::new(),
            comparison_in_force,
            errors_checked_by_kind_only: 0,
            mode,
            defaults: DefaultsProvenance::default(),
            isolation,
            copy_scan,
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
    pub(super) fn finish(mut self, at: String) -> FinishedAttempt {
        let event = &mut self.event;
        event.passed = event.reasons.is_empty();
        event.at = at;
        event.plan_digest = self.plan.as_deref().map(digest);
        event.observations_digest = self.observations.as_deref().map(digest);
        let mut bound = serde_json_map();
        if let Some(baseline) = &event.baseline_digest {
            bound.insert("baseline-set".into(), json!(baseline));
        }
        if let Some(contract) = &event.contract_digest {
            bound.insert("contract".into(), json!(contract));
        }
        if let Some(policy) = &event.policy_digest {
            bound.insert("policy".into(), json!(policy));
        }
        let mut sealed_obj = json!({
            "status": self.sealed_status,
            "batch_size": self.sealed_batch_size,
            "remaining": self.sealed_remaining,
        });
        if let Some(reason) = &self.sealed_reason {
            sealed_obj["reason"] = json!(reason);
        }
        if let Some(revealed_digest) = &self.sealed_revealed_digest {
            sealed_obj["revealed_digest"] = json!(revealed_digest);
        }
        let mut independence = json!({
            "sealed": sealed_obj,
            "execution_isolation": {
                "method": self.isolation.method.as_str(),
                "original_absent_checked": self.isolation.original_absent_checked,
            },
        });
        if let Some(commitment) = &self.hidden_commitment {
            independence["hidden"] = json!({
                "commitment_digest": commitment,
                "status": self.hidden_status,
            });
        }
        if let Some(scan) = &self.copy_scan {
            let mut scan_obj = json!({
                "status": scan.status.as_str(),
            });
            if let Some(fp_digest) = &scan.fingerprints_digest {
                scan_obj["fingerprints_digest"] = json!(fp_digest);
            }
            if let Some(reason) = &scan.reason {
                scan_obj["reason"] = json!(reason);
            }
            if !scan.matches.is_empty() {
                scan_obj["matches"] = json!(
                    scan.matches
                        .iter()
                        .map(|m| {
                            json!({
                                "target_path": m.target_path,
                                "original_path": m.original_path,
                                "snippet": m.snippet,
                                "kind": m.kind.as_str(),
                            })
                        })
                        .collect::<Vec<_>>()
                );
            }
            if !scan.too_small_files.is_empty() {
                scan_obj["too_small_files"] = json!(scan.too_small_files);
            }
            independence["copy_scan"] = scan_obj;
        }
        let mut arms = Vec::new();
        if let Some(visible) = &self.report {
            arms.push(visible.to_json());
        }
        if let Some(hidden) = &self.hidden_report {
            let mut hidden_arm = json!({
                "kind": "hidden",
                "counts": hidden.counts(),
                "points": [],
                "unapplied": [],
            });
            if let Some(reason) = &self.hidden_reason {
                hidden_arm["reason"] = json!(reason);
            }
            arms.push(hidden_arm);
        }
        if let Some(sealed) = &self.sealed_report {
            arms.push(sealed.to_json());
        }
        let defaults_json = json!({
            "contract": self.defaults.contract.as_str(),
            "policy": self.defaults.policy.as_str(),
            "checkers": self.defaults.checkers.as_str(),
        });
        let checks = &self.checks;
        let mut report = json!({
            "schema": EVIDENCE_SCHEMA,
            "inputs_digest": event.inputs_digest,
            "source": self.source,
            "tool": self.tool,
            "mode": self.mode.as_str(),
            "defaults": defaults_json.clone(),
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
        if let Some(plan) = &event.plan_digest {
            report["arm_plan_digest"] = json!(plan);
        }
        if let Some(observations) = &event.observations_digest {
            report["target_observations_digest"] = json!(observations);
        }
        let original_digest = self.original_observations.as_deref().map(digest);
        if let Some(digest) = &original_digest {
            report["original_observations_digest"] = json!(digest);
        }
        if !event.reasons.is_empty() {
            report["reasons"] = json!(event.reasons);
        }
        if self.report.is_some() || self.hidden_report.is_some() || self.sealed_report.is_some() {
            let mut combined: BTreeMap<String, u64> = BTreeMap::new();
            for arm in self
                .report
                .iter()
                .chain(self.hidden_report.iter())
                .chain(self.sealed_report.iter())
            {
                for (status, n) in arm.counts() {
                    *combined.entry(status.to_owned()).or_default() += n as u64;
                }
            }
            event.counts = combined;
        }
        let mut public_warnings = self.warnings.clone();
        if self.report.is_some() || self.sealed_report.is_some() || !public_warnings.is_empty() {
            public_warnings.extend(
                self.report
                    .iter()
                    .chain(self.sealed_report.iter())
                    .flat_map(|r| r.warnings.iter().cloned()),
            );
            report["warnings"] = json!(public_warnings);
        }

        let private_bundle = self.full_plan.as_ref().map(|full_plan| {
            let mut full_arms = Vec::new();
            if let Some(visible) = &self.report {
                full_arms.push(visible.to_json());
            }
            if let Some(hidden) = &self.hidden_report {
                full_arms.push(hidden.to_json());
            }
            if let Some(sealed) = &self.sealed_report {
                full_arms.push(sealed.to_json());
            }
            let mut full_report = json!({
                "schema": EVIDENCE_SCHEMA,
                "inputs_digest": event.inputs_digest,
                "source": self.source,
                "tool": self.tool,
                "mode": self.mode.as_str(),
                "defaults": defaults_json,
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
                "arm_plan_digest": digest(full_plan),
            });
            if let Some(full_obs) = &self.full_observations {
                full_report["target_observations_digest"] = json!(digest(full_obs));
            }
            if let Some(full_orig) = &self.full_original_observations {
                full_report["original_observations_digest"] = json!(digest(full_orig));
            }
            if !self.full_reasons.is_empty() {
                full_report["reasons"] = json!(self.full_reasons);
            }
            let mut full_warnings = self.warnings;
            if self.report.is_some()
                || self.hidden_report.is_some()
                || self.sealed_report.is_some()
                || !full_warnings.is_empty()
            {
                full_warnings.extend(
                    self.report
                        .iter()
                        .chain(self.hidden_report.iter())
                        .chain(self.sealed_report.iter())
                        .flat_map(|r| r.warnings.iter().cloned()),
                );
                full_report["warnings"] = json!(full_warnings);
            }
            let hidden_list: Vec<&str> = self.hidden_ids.iter().map(String::as_str).collect();
            let bundle = json!({
                "hidden_commitment": self.hidden_commitment,
                "hidden_ids": hidden_list,
                "full_plan": parse_strict(full_plan).expect("full plan is valid JSON"),
                "full_target_observations": self.full_observations.as_deref().map(|s| parse_strict(s).expect("full target observations are valid JSON")),
                "full_original_observations": self.full_original_observations.as_deref().map(|s| parse_strict(s).expect("full original observations are valid JSON")),
                "full_report": full_report,
            });
            canonical_json(&bundle).expect("private bundle is canonicalizable")
        });

        let independence_summary = crate::confidence::independence_from_report(&report);
        let report = canonical_json(&report).expect("report is canonicalizable");
        let report_digest = digest(&report);
        event.report_digest = Some(report_digest.clone());
        let objects = [
            event.plan_digest.clone().zip(self.plan),
            event.observations_digest.clone().zip(self.observations),
            original_digest.zip(self.original_observations),
            self.revealed_batch,
            Some((report_digest, report)),
        ]
        .into_iter()
        .flatten()
        .map(|(digest, text)| StagedObject::text(digest, text))
        .collect();
        FinishedAttempt {
            event: self.event,
            objects,
            report: self.report,
            private_bundle,
            comparison_in_force: self.comparison_in_force,
            errors_checked_by_kind_only: self.errors_checked_by_kind_only,
            independence: independence_summary,
            defaults: self.defaults,
        }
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

fn sample_hidden(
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

/// Kernel-private key and binding of the hidden partition for one set of bound inputs.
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
        "unit": unit,
        "policy": policy,
        "contract": contract,
        "baseline": baseline,
        "eligible": eligible,
    });
    let key = digest(canonical_json(&binding).expect("binding is canonicalizable"));
    (format!("hidden-{}", &key[7..]), binding)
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
            "invalid hidden partition record",
        )
    };
    let record = parse_strict(&text).map_err(|_| malformed())?;
    if record.get("binding") != Some(binding) {
        return Err(malformed());
    }
    let ids = record
        .get("hidden_ids")
        .and_then(Json::as_array)
        .ok_or_else(malformed)?;
    let mut hidden = BTreeSet::new();
    for id in ids {
        let id = id.as_str().ok_or_else(malformed)?;
        let canonical_next = hidden.last().is_none_or(|last: &String| last.as_str() < id);
        if !canonical_next
            || eligible_ids
                .binary_search_by(|e| e.as_str().cmp(id))
                .is_err()
        {
            return Err(malformed());
        }
        hidden.insert(id.to_owned());
    }
    if hidden.len() as u64 != k {
        return Err(malformed());
    }
    Ok(Some(hidden))
}

/// Reuse the partition persisted for these bound inputs, or draw and persist it first.
fn hidden_partition(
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
    let ids = sample_hidden(tx, eligible_ids, k as usize)?;
    let record = json!({"binding": binding, "hidden_ids": ids});
    tx.put_private(
        key,
        canonical_json(&record).expect("partition record is canonicalizable"),
    )?;
    Ok(ids.into_iter().collect())
}

fn build_arm_plans(
    plan_points: &[PlannedPoint],
    hidden_ids: &BTreeSet<String>,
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
    let mut hidden_points = Vec::new();
    for point in plan_points {
        if hidden_ids.contains(&point.scenario_id) {
            hidden_points.push(point_json(point));
        } else {
            visible_points.push(point_json(point));
        }
    }
    let hidden_count = hidden_points.len();
    let full_plan = json!({
        "arms": [
            {"kind": "visible", "points": visible_points},
            {"kind": "hidden", "points": hidden_points},
        ]
    });
    let public_plan = json!({
        "arms": [
            {"kind": "visible", "points": visible_points},
            {"kind": "hidden", "commitment_digest": commitment, "count": hidden_count},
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
        hidden_ids: &BTreeSet<String>,
    ) -> (CompareReport, CompareReport) {
        let mut visible_plan = Vec::new();
        let mut hidden_plan = Vec::new();
        for point in plan {
            if hidden_ids.contains(&point.scenario_id) {
                hidden_plan.push(point);
            } else {
                visible_plan.push(point);
            }
        }
        let (visible_reply, hidden_reply) = match reply {
            Some(reply) => {
                let (v, h) = split_reply(reply, hidden_ids);
                (Some(v), Some(h))
            }
            None => (None, None),
        };
        let mut visible_report =
            self.compare_arm(visible_plan, contract, visible_reply, "visible", |rule| {
                rule.scenario
                    .as_ref()
                    .is_some_and(|id| hidden_ids.contains(id))
            });
        visible_report
            .warnings
            .retain(|warning| !hidden_ids.iter().any(|id| warning.contains(id.as_str())));
        let hidden_report =
            self.compare_arm(hidden_plan, contract, hidden_reply, "hidden", |rule| {
                rule.scenario
                    .as_ref()
                    .is_some_and(|id| !hidden_ids.contains(id))
            });
        (visible_report, hidden_report)
    }
}

pub(super) fn split_reply(
    reply: ExecutionReply,
    hidden_ids: &BTreeSet<String>,
) -> (ExecutionReply, ExecutionReply) {
    let mut visible = ExecutionReply::default();
    let mut hidden = ExecutionReply::default();
    for obs in reply.observations {
        if hidden_ids.contains(&obs.scenario_id) {
            hidden.observations.push(obs);
        } else {
            visible.observations.push(obs);
        }
    }
    for failure in reply.failures {
        if hidden_ids.contains(&failure.scenario_id) {
            hidden.failures.push(failure);
        } else {
            visible.failures.push(failure);
        }
    }
    (visible, hidden)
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
                            "baseline" | "target" => canonicalize_observation(pvalue)?,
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
        .get("original_observations_digest")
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
    hidden_ids: &BTreeSet<String>,
) -> Result<(String, String), ata_types::value::DecodeError> {
    let mut full = String::from("[");
    let mut public = String::from("[");
    let mut first_public = true;
    for (index, record) in reply.observations.iter_mut().enumerate() {
        let is_hidden = hidden_ids.contains(&record.scenario_id);
        let canonical = record.take_received_canonical()?;
        if index != 0 {
            full.push(',');
        }
        full.push_str(&canonical);
        if !is_hidden {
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

fn filter_replay_records(text: &str, hidden_ids: &BTreeSet<String>) -> Result<String, String> {
    let (_, filtered) = canonicalize_replay_records(text, Some(hidden_ids))?;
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
    hidden_ids: Option<&BTreeSet<String>>,
) -> Result<(String, String), String> {
    let json = parse_strict(text).map_err(|err| err.to_string())?;
    let records = json.as_array().ok_or("replay records must be an array")?;
    let mut canonical = String::from("[");
    let mut filtered = String::from("[");
    let mut first_filtered = true;
    for (index, record) in records.iter().enumerate() {
        let decoded = match record.get("schema") {
            Some(_) => PointObservation::from_json(record, true),
            None => PointObservation::from_json(record, false),
        };
        let mut decoded = decoded.map_err(|err| err.to_string())?;
        let is_hidden = hidden_ids.is_some_and(|ids| ids.contains(&decoded.scenario_id));
        let entry = decoded
            .take_received_canonical()
            .map_err(|err| err.to_string())?;
        if index != 0 {
            canonical.push(',');
        }
        canonical.push_str(&entry);
        if hidden_ids.is_some() && !is_hidden {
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

fn resolve_effective_checks(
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

fn serde_json_map() -> ata_types::json::serde_json::Map<String, Json> {
    ata_types::json::serde_json::Map::new()
}

#[cfg(test)]
mod tests {
    use super::validate_replay_records;
    use ata_types::json::{canonical_json, serde_json::json};

    #[test]
    fn validate_replay_records_rejects_foreign_schema() {
        let sid = format!("sha256:{}", "0".repeat(64));
        let valid_with_schema = canonical_json(&json!([{
            "schema": ata_types::scenario::SCHEMA,
            "scenario_id": sid,
            "point": "after-call",
            "observation": {"result": {"ok": 1}}
        }]))
        .unwrap();
        validate_replay_records(&valid_with_schema).unwrap();

        let valid_without_schema = canonical_json(&json!([{
            "scenario_id": sid,
            "point": "after-call",
            "observation": {"result": {"ok": 1}}
        }]))
        .unwrap();
        validate_replay_records(&valid_without_schema).unwrap();

        let foreign = canonical_json(&json!([{
            "schema": "urn:ata-protocol:schema:scenario:foreign-0",
            "scenario_id": sid,
            "point": "after-call",
            "observation": {"result": {"ok": 1}}
        }]))
        .unwrap();
        let err = validate_replay_records(&foreign).unwrap_err();
        assert!(err.contains("schema"), "{err}");
    }
}
