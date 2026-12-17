//! Sealed-pool phase of a gate attempt.

use std::collections::BTreeSet;

use ata_types::api::GateOptions;
use ata_types::baseline::BaselineSet;
use ata_types::contract::Contract;
use ata_types::json::digest;
use ata_types::policy::{GatePolicy, ToolSealedDefaults, VerificationMode};
use ata_types::scenario::Scenario;
use ata_types::sealed::{RevealedBatch, SealedEntry, SealedPool};
use ata_types::sides::DiscoveredUnit;

use super::Attempt;
use crate::Kernel;
use crate::context::{Context, sealed_pool_key};
use crate::plan::{sealed_entries_plan, stamp_baseline_kinds};

impl Kernel {
    /// Phase 2: draw and execute unspent sealed scenarios (only when Phase 1 passed and B0 exists).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_sealed_phase(
        &mut self,
        unit: &str,
        discovered: &DiscoveredUnit,
        ctx: &mut Context,
        attempt: &mut Attempt,
        options: &GateOptions,
        contract: &Contract,
        policy: &GatePolicy,
        tool_sealed: Option<ToolSealedDefaults>,
        b0_digest: &str,
        pool: &mut SealedPool,
        revision: &str,
        original_revision: Option<&str>,
    ) {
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
                    attempt.sealed_reason = Some("insufficient unspent sealed scenarios".into());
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
            let run_result = self
                .target
                .run(unit.to_owned(), revision.to_owned(), drawn_scenarios);
            let (run_err, reply) = match run_result {
                Ok(mut reply) => {
                    match reply
                        .observations
                        .iter_mut()
                        .try_for_each(|record| record.take_received_canonical().map(drop))
                    {
                        Ok(()) => (None, Some(reply)),
                        Err(err) => (Some(format!("invalid target replay record: {err}")), None),
                    }
                }
                Err(err) => (Some(format!("target.run: {}", err.message)), None),
            };
            let mut sealed_report =
                self.compare_arm(sealed_plan, contract, reply, "sealed", |rule| {
                    rule.scenario
                        .as_ref()
                        .is_some_and(|id| !drawn_ids.contains(id))
                });
            stamp_baseline_kinds(&mut sealed_report, &drawn);
            let drawn_baseline = BaselineSet {
                unit: unit.to_owned(),
                source: Some(discovered.source.clone()),
                revision: original_revision.unwrap_or_default().to_owned(),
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
}
