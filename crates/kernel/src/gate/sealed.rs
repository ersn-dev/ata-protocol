//! Sealed inputs: how many a check needs, the batches made and stored for it, and the second
//! phase of the gate, which runs all of them on the target (verification §4.2).

use std::collections::BTreeSet;

use ata_types::api::{ApiError, GateEnvironment};
use ata_types::contract::Contract;
use ata_types::independence::{SealedBatchSummary, SealedSummary};
use ata_types::json::digest;
use ata_types::policy::{GatePolicy, ToolSealedDefaults, VerificationMode};
use ata_types::sealed::{RevealedBatch, SealedBatch, SealedEntry, SealedStore};
use ata_types::sides::{DiscoveredUnit, MadeFrom, MakeBatch, SideError};

use super::attempt::Attempt;
use crate::context::{Baseline, Context};
use crate::plan::{sealed_entries_plan, stamp_baseline_kinds};
use crate::{Kernel, count_errors_checked_by_kind_only, side_failure};

/// How many inputs a batch needs at least when neither a policy nor the tool asks for more.
const DEFAULT_MINIMUM: u64 = 30;

/// How many inputs each batch needs at least; 0 when the sealed arm is off (verification §6.1).
pub(crate) fn sealed_minimum(
    policy: &GatePolicy,
    tool: Option<ToolSealedDefaults>,
    mode: VerificationMode,
) -> u64 {
    let tool = tool.unwrap_or_default();
    let strict = mode == VerificationMode::Strict;
    let minimum = match (policy.sealed, tool.batch_size) {
        (Some(approved), _) => approved.batch_size,
        (None, Some(0)) if !strict => 0,
        (None, size) => size.unwrap_or(0).max(DEFAULT_MINIMUM),
    };
    if strict && minimum > 0 {
        let doubled = minimum.saturating_mul(2);
        doubled.max(tool.strict_batch_size.unwrap_or(0))
    } else {
        minimum
    }
}

/// Whether `new` asks for fewer sealed inputs than `old` in any mode, or lets a gate pass that
/// `old` fails because there are none.
pub(crate) fn weakens_sealed(
    old: &GatePolicy,
    new: &GatePolicy,
    tool: Option<ToolSealedDefaults>,
) -> bool {
    let required = |policy: &GatePolicy| policy.sealed.is_some_and(|sealed| sealed.batch_size > 0);
    required(old) && !required(new)
        || [VerificationMode::Default, VerificationMode::Strict]
            .into_iter()
            .any(|mode| sealed_minimum(new, tool, mode) < sealed_minimum(old, tool, mode))
}

/// Why a check has no sealed inputs although gates before it had some.
pub(crate) const ALL_TRIED: &str = "every possible sealed input was already tried, and those that earlier gates revealed now run with the visible inputs";

/// The sealed inputs that a check has.
pub(crate) enum Sealed {
    /// Every stored batch; all of them run.
    Stored(SealedStore),
    /// There are none, for this reason. It fails a gate only under an approved minimum.
    Nothing(String),
    /// There are no others: gates revealed all that could be made, so they are visible now.
    AllTried(SealedStore),
    /// Too few, for this reason, so none of them runs.
    TooFew(String, SealedStore),
}

impl Kernel {
    /// The sealed batches for a check of the active baseline: what is stored, and what is missing
    /// or below `minimum` made now. New batches are stored together, or none of them is.
    pub(crate) fn sealed_batches(
        &mut self,
        ctx: &mut Context,
        unit: &DiscoveredUnit,
        baseline: &Baseline,
        contract: &Contract,
        minimum: u64,
        env: GateEnvironment,
    ) -> Result<Sealed, ApiError> {
        let cannot_make = if env == GateEnvironment::Separate || self.sealed_inputs.is_none() {
            Some("none can be made here; run `ata reproduce` with the original")
        } else if baseline.earlier_batch_lost {
            Some(
                "none can be made while inputs that an earlier gate revealed cannot be read; restore the lost files in `.ata/objects/`",
            )
        } else {
            None
        };
        let mut store = ctx.sealed_store(baseline, contract)?;
        if cannot_make.is_none() && store.entries().next().is_none() {
            // Only a check that cannot ask again relies on the note that no more inputs exist.
            store.batches.clear();
        }
        let stored = store.batches.len();
        let mut nothing = "no recorded input can be varied any further".to_owned();
        for made_from in [MadeFrom::Start, MadeFrom::Added, MadeFrom::Generator] {
            let (mut kept, mut exhausted) = (0, false);
            for batch in &store.batches {
                // A later addition asks for a batch of its own.
                if batch.made_from == made_from
                    && (made_from != MadeFrom::Added || batch.baseline_digest == baseline.digest)
                {
                    kept += batch.entries.len() as u64;
                    exhausted |= batch.exhausted;
                }
            }
            if kept >= minimum || exhausted {
                continue;
            }
            let inputs = match made_from {
                MadeFrom::Start | MadeFrom::Added => {
                    let inputs = baseline.inputs(made_from);
                    if inputs.is_empty() {
                        continue;
                    }
                    inputs
                }
                MadeFrom::Generator => {
                    if let Some(why) = cannot_make {
                        if kept > 0 {
                            let reason = format!("too few sealed inputs are stored, and {why}");
                            return Ok(Sealed::TooFew(reason, store));
                        }
                        continue;
                    }
                    if !self
                        .sealed_inputs
                        .as_ref()
                        .is_some_and(|maker| maker.has_generators(&unit.id))
                    {
                        continue;
                    }
                    Vec::new()
                }
            };
            if let Some(why) = cannot_make {
                if kept > 0 {
                    let reason = format!("too few sealed inputs are stored, and {why}");
                    return Ok(Sealed::TooFew(reason, store));
                }
                nothing = format!("no sealed input is stored, and {why}");
                continue;
            }
            let known_ids = baseline.sealed_known_ids(&store, contract);
            let batch = self.make_batch(
                made_from,
                MakeBatch {
                    unit: unit.id.clone(),
                    source: unit.source.clone(),
                    revision: baseline.set.revision.clone(),
                    made_from,
                    inputs,
                    known_ids,
                    contract: contract.clone(),
                    minimum: minimum - kept,
                },
                &baseline.digest,
            )?;
            kept += batch.entries.len() as u64;
            let all_tried = batch.exhausted && !baseline.revealed.is_empty();
            if kept == 0 && batch.exhausted && !all_tried && batch.failed + batch.changing == 0 {
                continue;
            }
            if kept == 0 && !all_tried || kept < minimum && !batch.exhausted {
                let reason = format!(
                    "too few sealed inputs could be made: the original failed on {}, {} gave another result in a second run, and {}",
                    batch.failed,
                    batch.changing,
                    if batch.exhausted {
                        "no other inputs exist"
                    } else {
                        "the time or the number of attempts ran out"
                    }
                );
                store.batches.push(batch);
                return Ok(Sealed::TooFew(reason, store));
            }
            store.batches.push(batch);
        }
        if store.batches.is_empty() {
            return Ok(Sealed::Nothing(nothing));
        }
        if store.batches.len() > stored {
            ctx.put_sealed_store(baseline, &store)?;
        }
        if store.entries().next().is_none() {
            return Ok(Sealed::AllTried(store));
        }
        Ok(Sealed::Stored(store))
    }

    /// Ask the maker for one batch and refuse entries that are known, repeated or unusable.
    fn make_batch(
        &mut self,
        made_from: MadeFrom,
        request: MakeBatch,
        baseline_digest: &str,
    ) -> Result<SealedBatch, ApiError> {
        let failure = |message: String| side_failure("sealed_inputs.make", SideError { message });
        let mut known = request.known_ids.clone();
        let maker = self.sealed_inputs.as_mut();
        let made = maker
            .expect("a kernel without a maker asks for no batch")
            .make(request)
            .map_err(|err| failure(err.message))?;
        let mut entries = Vec::with_capacity(made.entries.len());
        for entry in made.entries {
            let entry = entry.validate_and_canonicalize().map_err(failure)?;
            self.check_observations(std::slice::from_ref(&entry.scenario))?;
            if !known.insert(entry.scenario.scenario_id.clone()) {
                return Err(failure("an input is repeated or already known".into()));
            }
            entries.push(entry);
        }
        Ok(SealedBatch {
            made_from,
            baseline_digest: baseline_digest.to_owned(),
            failed: made.failed,
            changing: made.changing,
            exhausted: made.exhausted,
            entries,
        })
    }

    /// Phase 2 of the gate, once everything visible and hidden passed: get the sealed batches,
    /// run every one on the target and reveal what ran.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sealed_phase(
        &mut self,
        ctx: &mut Context,
        attempt: &mut Attempt,
        unit: &DiscoveredUnit,
        baseline: Option<&Baseline>,
        contract: &Contract,
        policy: &GatePolicy,
        env: GateEnvironment,
        revision: String,
    ) {
        let tool = self.target.default_policy(&unit.source);
        let minimum = sealed_minimum(policy, tool.and_then(|tool| tool.sealed), attempt.mode);
        if minimum == 0 {
            return;
        }
        let nothing = |attempt: &mut Attempt, reason: String| {
            if policy.sealed.is_some() {
                attempt.reason(format!("gate policy requires sealed inputs, but {reason}"));
            }
            attempt.sealed_unavailable(reason);
        };
        let Some(baseline) = baseline else {
            return nothing(attempt, "no recorded input exists".into());
        };
        let store = match self.sealed_batches(ctx, unit, baseline, contract, minimum, env) {
            Ok(Sealed::Stored(store)) => store,
            Ok(Sealed::Nothing(reason)) => return nothing(attempt, reason),
            Ok(Sealed::AllTried(store)) => {
                attempt.sealed.batches = store.batches.iter().map(|b| summary(b, 0)).collect();
                return attempt.sealed_unavailable(ALL_TRIED.into());
            }
            Ok(Sealed::TooFew(reason, store)) => {
                attempt.sealed.batches = store.batches.iter().map(|b| summary(b, 0)).collect();
                attempt.reason(reason.clone());
                return attempt.sealed_unavailable(reason);
            }
            Err(err) => {
                attempt.reason(err.to_string());
                return attempt.sealed_unavailable(err.to_string());
            }
        };
        let batches = store
            .batches
            .iter()
            .map(|batch| summary(batch, batch.entries.len() as u64))
            .collect();
        let entries: Vec<SealedEntry> = store
            .batches
            .into_iter()
            .flat_map(|batch| batch.entries)
            .collect();
        let scenarios = entries.iter().map(|entry| entry.scenario.clone()).collect();
        let run = self
            .target
            .run(unit.id.clone(), revision, scenarios)
            .map_err(|err| format!("target.run: {}", err.message))
            .and_then(|mut reply| {
                let mut records = reply.observations.iter_mut();
                records
                    .try_for_each(|record| record.take_received_canonical().map(drop))
                    .map_err(|err| format!("invalid target replay record: {err}"))?;
                Ok(reply)
            });
        let (reply, run_error) = match run {
            Ok(reply) => (Some(reply), None),
            Err(err) => (None, Some(err)),
        };
        let ids: BTreeSet<&str> = entries
            .iter()
            .map(|entry| entry.scenario.scenario_id.as_str())
            .collect();
        let plan = sealed_entries_plan(&entries);
        let mut report = self.compare_arm(plan, contract, reply, "sealed", |rule| {
            let scenario = rule.scenario.as_deref();
            scenario.is_some_and(|id| !ids.contains(id))
        });
        stamp_baseline_kinds(&mut report, &entries);
        attempt.errors_checked_by_kind_only += count_errors_checked_by_kind_only(
            &report,
            entries.iter().flat_map(|entry| &entry.observations),
            contract.compare,
        );
        let failure = if let Some(err) = run_error {
            attempt.reason(format!("sealed arm failed: {err}"));
            Some(err)
        } else if !report.complete() {
            attempt.checks.completeness = "fail";
            attempt.reason("sealed observations are incomplete");
            Some("sealed observations are incomplete".into())
        } else if !report.no_mismatch() {
            attempt.checks.comparison = "fail";
            attempt.reason("sealed arm failed comparison");
            Some("sealed arm failed comparison".into())
        } else {
            None
        };
        attempt.sealed = SealedSummary {
            status: if failure.is_none() { "pass" } else { "fail" }.into(),
            batch_size: entries.len() as u64,
            batches,
            reason: failure,
        };
        attempt.sealed_report = Some(report);
        let revealed = RevealedBatch {
            unit: unit.id.clone(),
            baseline_digest: baseline.digest.clone(),
            entries,
        }
        .to_canonical();
        let revealed_digest = digest(&revealed);
        attempt.event.revealed_digest = Some(revealed_digest.clone());
        attempt.revealed_batch = Some((revealed_digest, revealed));
        attempt.spent_store = Some(baseline.emptied_store());
    }
}

fn summary(batch: &SealedBatch, count: u64) -> SealedBatchSummary {
    SealedBatchSummary {
        made_from: batch.made_from,
        count,
        failed: batch.failed,
        changing: batch.changing,
        exhausted: batch.exhausted,
    }
}
