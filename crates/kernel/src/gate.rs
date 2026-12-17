//! The gate flow: one gate attempt from discovery through checks, comparison and sealed phase.

mod arms;
mod attempt;
mod configured_checks;
mod partition;
mod sealed;

use arms::build_arm_plans;
pub(super) use attempt::{Attempt, FinishedAttempt};
use configured_checks::{copy_scan_failure_reason, resolve_effective_checks};
use partition::hidden_partition;
pub(super) use partition::{eligible_ids, persisted_partition};

use std::collections::BTreeSet;

use ata_types::api::{GateEnvironment, GateOptions};
use ata_types::compare::{CompareRequest, ComparisonInForce};
use ata_types::json::{canonical_json, digest, serde_json::json};
use ata_types::policy::{CheckScenarios, DefaultsSource};
use ata_types::scenario::{ExecutionReply, Scenario};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::DiscoveredUnit;

use crate::context::{Context, merge_baseline};
use crate::plan::{
    combined_plan, combined_scenarios, sealed_entries_plan, stamp_baseline_kinds,
    validate_contract_for_unit,
};
use crate::replay_records::{filter_replay_records, validate_replay_records};
use crate::{Kernel, side_failure};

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
            self.run_sealed_phase(
                unit,
                discovered,
                ctx,
                attempt,
                options,
                &contract,
                &policy,
                tool_policy.as_ref().and_then(|p| p.sealed),
                b0_digest,
                pool,
                &revision,
                original_revision.as_deref(),
            );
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
}
