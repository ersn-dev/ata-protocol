//! Reproduce and replay flow: re-run the original side against recorded baselines, replay
//! the target, compare visible/hidden arms, and bind the verification context digest.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{CompareReport, CompareRequest, ComparisonInForce, ComparisonSource};
use ata_types::contract::Contract;
use ata_types::json::{digest, is_digest};
use ata_types::policy::{DefaultsSource, VerificationMode};
use ata_types::scenario::{ExecutionReply, PointObservation, Scenario};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::{DiscoveredUnit, PrerequisiteResult, prerequisite_drift};
use ata_types::state::{Event, ReproduceEvent, Session, StagedObject, verification_context};

use crate::context::{Baseline, Context};
use crate::gate::{
    ALL_TRIED, Sealed, persisted_partition, record_text, record_texts, sealed_minimum,
};
use crate::plan::{
    baseline_plan, build_baseline, combined_plan, combined_scenarios, sealed_entries_plan,
    stamp_baseline_kinds, validate_contract_for_unit,
};
use crate::{
    Kernel, count_errors_checked_by_kind_only, error, side_failure, unauthenticated_history,
    unknown,
};

pub(crate) enum AgentHidden {
    None,
    Partitioned(BTreeSet<String>),
    Unpartitioned,
}

pub(crate) struct ReplayOutcome {
    pub(crate) status: Result<(), String>,
    pub(crate) full_records: Option<String>,
    pub(crate) public_records: Option<String>,
    pub(crate) visible_report: CompareReport,
    pub(crate) hidden_report: Option<CompareReport>,
}

/// One complete set of records from the original and the prerequisite results it ran under.
pub(crate) struct OriginalRun {
    pub(crate) set: BaselineSet,
    pub(crate) prerequisites: BTreeMap<String, PrerequisiteResult>,
}

/// Why the original does not reproduce a baseline.
pub(crate) struct NotReproduced {
    pub(crate) reason: String,
    pub(crate) warnings: Vec<String>,
}

impl Kernel {
    /// Reproduce a unit's baseline on the original side, make and store the sealed batches for a
    /// gate without the original, and append a signed `reproduce` event.
    pub fn reproduce(
        &mut self,
        unit: String,
        fingerprints_digest: Option<String>,
        fingerprints_object: Option<StagedObject>,
    ) -> Result<ReproduceResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let Some(discovered) = ctx.units(true).into_iter().find(|u| u.id == unit) else {
            return Err(unknown(&unit));
        };
        self.require_supported(&ctx.session, &discovered)?;
        if let Some(fp_digest) = &fingerprints_digest
            && !is_digest(fp_digest)
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "invalid fingerprints digest",
            ));
        }
        if let Some(fp_obj) = &fingerprints_object
            && fingerprints_digest.as_deref() != Some(fp_obj.digest.as_str())
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                "fingerprints object digest does not match fingerprints_digest",
            ));
        }
        self.finish_interrupted(&mut ctx, &unit)?;
        let baseline = ctx.baseline(&unit)?;
        let b0 = &baseline.set;
        if let Some(baseline_source) = &b0.source
            && baseline_source != &discovered.source
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "stale baseline: unit source changed from {:?} to {:?}",
                    baseline_source, discovered.source
                ),
            ));
        }
        let (contract, _, _) = self.contract_in_force(&ctx, &discovered)?;
        let original_revision = self
            .original
            .revision(unit.clone(), discovered.source.clone())
            .map_err(|err| side_failure("original.revision", err))?;
        if original_revision != b0.revision {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "stale original revision: current {original_revision:?} does not match active baseline {:?}",
                    b0.revision
                ),
            ));
        }
        // A separate gate cannot read the pool; it relies on this event.
        if let Some(reason) = self.unrecorded_inputs(&ctx, &baseline)? {
            return Err(error(ErrorCode::InvalidRequest, reason));
        }
        let mut records = None;
        self.reproduce_baseline(&discovered, &baseline, &contract, &mut records)
            .map_err(|failed| error(ErrorCode::SideFailure, failed.reason))?;
        let tool = self.target.default_policy(&discovered.source);
        // The mode of the later gate is unknown, so there must be enough for a strict one.
        let minimum = sealed_minimum(
            &ctx.active_policy(&unit)?,
            tool.and_then(|tool| tool.sealed),
            VerificationMode::Strict,
        );
        let mut sealed_unavailable = None;
        if minimum > 0 {
            let env = GateEnvironment::Local;
            match self.sealed_batches(&mut ctx, &discovered, &baseline, &contract, minimum, env)? {
                Sealed::Stored(_) => {}
                Sealed::Nothing(reason) => sealed_unavailable = Some(reason),
                Sealed::AllTried(_) => sealed_unavailable = Some(ALL_TRIED.into()),
                Sealed::TooFew(reason, _) => return Err(error(ErrorCode::SideFailure, reason)),
            }
        }
        let obs_text = records.expect("a reproduced baseline has replay records");
        let original_observations_digest = digest(&obs_text);
        let mut objects = vec![StagedObject::text(
            original_observations_digest.clone(),
            obs_text,
        )];
        if let Some(fp_obj) = fingerprints_object {
            objects.push(fp_obj);
        }
        let event = ReproduceEvent {
            at: self.clock.now(),
            unit: unit.clone(),
            baseline_digest: baseline.digest.clone(),
            original_revision: original_revision.clone(),
            fingerprints_digest: fingerprints_digest.clone(),
            original_observations_digest: original_observations_digest.clone(),
        };
        let log_event = ctx.tx.commit(Event::Reproduce(event), objects)?;
        Ok(ReproduceResponse {
            event: log_event,
            unit,
            baseline_digest: baseline.digest,
            original_revision,
            fingerprints_digest,
            original_observations_digest,
            sealed_unavailable,
        })
    }

    /// The unit's approved contract, or the implicit one under the tool's defaults.
    pub(crate) fn contract_in_force(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
    ) -> Result<(Contract, ComparisonSource, DefaultsSource), ApiError> {
        ctx.active_contract(
            &unit.id,
            self.target.default_compare(&unit.source),
            self.target.default_may_differ(&unit.source),
        )
    }

    /// Run the baseline's reproducible scenarios on the original again and compare them with
    /// its records; only approved exclusions relax equality (verification §4.3). `records`
    /// receives the replay even when it reproduces nothing.
    pub(crate) fn reproduce_baseline(
        &mut self,
        unit: &DiscoveredUnit,
        baseline: &Baseline,
        contract: &Contract,
        records: &mut Option<String>,
    ) -> Result<(), NotReproduced> {
        let failed = |reason: String| NotReproduced {
            reason,
            warnings: Vec::new(),
        };
        let b0 = &baseline.set;
        let revealed: Vec<SealedEntry> = baseline
            .revealed
            .iter()
            .filter(|entry| entry.baseline_kind == BaselineKind::Reproduced)
            .cloned()
            .collect();
        let scenarios = b0
            .scenarios
            .iter()
            .chain(revealed.iter().map(|entry| &entry.scenario))
            .cloned()
            .collect();
        let run = self
            .run_original(unit, scenarios, &BTreeSet::new(), Some(records))
            .map_err(|err| failed(err.message))?;
        if run.set.revision != b0.revision {
            return Err(failed(
                "original revision changed during baseline reproduction".into(),
            ));
        }
        if let Some(reason) = prerequisite_drift(&b0.required_commands, &run.prerequisites) {
            return Err(failed(reason));
        }
        let mut plan = baseline_plan(b0);
        plan.extend(sealed_entries_plan(&revealed));
        let report = self.comparator.reproduce(CompareRequest {
            plan,
            contract: contract.clone(),
            reply: Some(ExecutionReply {
                observations: run.set.observations,
                failures: Vec::new(),
            }),
        });
        if report.complete() && report.no_mismatch() {
            return Ok(());
        }
        Err(NotReproduced {
            reason: "original recording does not reproduce the baseline".into(),
            warnings: report.warnings,
        })
    }

    pub(crate) fn compare_in<T>(
        &mut self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        filter_for_agent: bool,
        metadata: impl FnOnce(Option<&str>, &Contract, &str) -> T,
    ) -> Result<(T, CompareReport, ComparisonInForce, u64), ApiError> {
        let unit = discovered.id.as_str();
        let (contract, source, _) = self.contract_in_force(ctx, discovered)?;
        let comparison_in_force = ComparisonInForce {
            settings: contract.compare,
            source,
        };
        let baseline = match ctx.active_baseline(unit)? {
            Some(baseline) => Some(baseline),
            None if ctx.awaits_recovery(unit) => {
                return Err(unauthenticated_history());
            }
            None if ctx.history.recovery.is_some() => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!(
                        "no trusted baseline for {unit:?}; baseline-free verification is not eligible after recovery"
                    ),
                ));
            }
            None if contract.digest().is_some() && !contract.scenarios.is_empty() => None,
            None => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!("no trusted baseline for {unit:?}"),
                ));
            }
        };
        let effective = baseline.as_ref().map(Baseline::effective);
        validate_contract_for_unit(&contract, effective.as_ref())?;
        let mut scenarios = combined_scenarios(effective.as_ref(), &contract);
        let hidden = if filter_for_agent {
            self.agent_hidden(ctx, discovered, baseline.as_ref(), &contract)?
        } else {
            AgentHidden::None
        };
        self.check_observations(&scenarios)?;
        let revision = self
            .target
            .prepare(unit.to_owned())
            .map_err(|err| side_failure("target.prepare", err))?;
        let metadata = metadata(
            baseline.as_ref().map(|baseline| baseline.digest.as_str()),
            &contract,
            &revision,
        );
        // A target can print what it is given, so an agent's comparison never runs a hidden input.
        let hidden_ids = match hidden {
            AgentHidden::None => BTreeSet::new(),
            AgentHidden::Partitioned(ids) => ids,
            AgentHidden::Unpartitioned => {
                scenarios.clear();
                BTreeSet::new()
            }
        };
        scenarios.retain(|scenario| !hidden_ids.contains(&scenario.scenario_id));
        let mut report = match scenarios.is_empty() {
            false => {
                let outcome = self.replay(
                    unit,
                    revision,
                    &scenarios,
                    effective.as_ref(),
                    contract,
                    false,
                    &hidden_ids,
                );
                outcome
                    .status
                    .map_err(|err| error(ErrorCode::SideFailure, err))?;
                outcome.visible_report
            }
            true => CompareReport {
                arm_kind: "visible".into(),
                points: Vec::new(),
                unexpected: Vec::new(),
                failures: Vec::new(),
                unapplied: Vec::new(),
                warnings: Vec::new(),
            },
        };
        if let Some(baseline) = &baseline {
            stamp_baseline_kinds(&mut report, &baseline.revealed);
        }
        self.contract_acceptance(ctx, discovered)?
            .stamp(&mut report);
        let errors_checked_by_kind_only = count_errors_checked_by_kind_only(
            &report,
            effective.iter().flat_map(|set| &set.observations),
            comparison_in_force.settings,
        );
        Ok((
            metadata,
            report,
            comparison_in_force,
            errors_checked_by_kind_only,
        ))
    }

    /// The agent view hides the partition persisted for the current bound inputs; before the
    /// first gate draws it, the agent sees no point at all.
    pub(crate) fn agent_hidden(
        &self,
        ctx: &Context,
        discovered: &DiscoveredUnit,
        baseline: Option<&Baseline>,
        contract: &Contract,
    ) -> Result<AgentHidden, ApiError> {
        let unit = discovered.id.as_str();
        let policy = ctx.active_policy(unit)?;
        let hidden_count = if policy.is_implicit() {
            let policy = self.target.default_policy(&discovered.source);
            policy.and_then(|policy| policy.hidden_count).unwrap_or(0)
        } else {
            policy.hidden_count
        };
        if hidden_count == 0 {
            return Ok(AgentHidden::None);
        }
        Ok(
            match persisted_partition(
                ctx.tx.as_ref(),
                unit,
                policy.digest().as_deref(),
                contract.digest().as_deref(),
                baseline,
                hidden_count,
            )? {
                Some(ids) => AgentHidden::Partitioned(ids),
                None => AgentHidden::Unpartitioned,
            },
        )
    }

    /// Run `scenarios` on the original and collect exactly one usable record per declared
    /// point. `new` holds the inputs an agent may see named in a refusal. `replay_records`
    /// receives the records as they arrived.
    pub(crate) fn run_original(
        &mut self,
        unit: &DiscoveredUnit,
        scenarios: Vec<Scenario>,
        new: &BTreeSet<String>,
        replay_records: Option<&mut Option<String>>,
    ) -> Result<OriginalRun, ApiError> {
        let (revision, mut reply) = self
            .original
            .run_scenarios(unit.id.clone(), unit.source.clone(), scenarios.clone())
            .map_err(|err| side_failure("original.run_scenarios", err))?;
        if let Some(records) = replay_records {
            *records = Some(record_text(&mut reply).map_err(|err| {
                error(
                    ErrorCode::SideFailure,
                    format!("invalid original replay record: {err}"),
                )
            })?);
        }
        let prerequisites = self
            .original
            .required_commands(&unit.source)
            .map_err(|err| side_failure("original.required_commands", err))?;
        // The precise reason can quote raw driver output or name a hidden scenario.
        let for_agent = self
            .agent_channel
            .then(|| match unusable_inputs(&scenarios, &reply) {
                unusable if unusable.is_empty() => {
                    "the original returned records that no input declares".to_owned()
                }
                unusable => format!(
                    "the original returned no usable result for {}",
                    self.name_inputs(&unusable, new)
                ),
            });
        let refused =
            |reason: String| error(ErrorCode::InvalidRequest, for_agent.unwrap_or(reason));
        if let Some(failure) = reply.failures.first() {
            return Err(refused(format!(
                "original scenario {} failed: {}",
                failure.scenario_id, failure.reason
            )));
        }
        let set = build_baseline(
            unit.id.clone(),
            unit.source.clone(),
            revision,
            prerequisites
                .iter()
                .map(|(name, result)| (name.clone(), result.stdout.clone()))
                .collect(),
            scenarios,
            reply.observations,
        )
        .map_err(refused)?;
        Ok(OriginalRun { set, prerequisites })
    }

    /// Name inputs in a refusal. An agent sees the names of `new` inputs only and the number of
    /// the others, because recorded inputs can be hidden (verification §6.5).
    pub(crate) fn name_inputs(&self, inputs: &BTreeSet<&str>, new: &BTreeSet<String>) -> String {
        let (mut named, recorded): (Vec<&str>, Vec<&str>) = inputs
            .iter()
            .copied()
            .partition(|id| !self.agent_channel || new.contains(*id));
        let count = format!("{} recorded inputs", recorded.len());
        if !recorded.is_empty() {
            named.push(&count);
        }
        named.join(", ")
    }

    /// The first observation component of `scenario` that the target does not support.
    pub(crate) fn unsupported_component(&self, scenario: &Scenario) -> Option<String> {
        let supported = self.target.identity().observations;
        scenario
            .points()
            .into_iter()
            .flat_map(|point| point.components)
            .find(|name| name != "result" && !supported.contains(name))
    }

    pub(crate) fn check_observations(&self, scenarios: &[Scenario]) -> Result<(), ApiError> {
        match scenarios
            .iter()
            .find_map(|scenario| self.unsupported_component(scenario))
        {
            Some(name) => Err(error(
                ErrorCode::UnsupportedObservation,
                format!("target does not support observation {name:?}"),
            )),
            None => Ok(()),
        }
    }

    pub(crate) fn context_digest(&self, session: &Session, unit: &str, source: &str) -> String {
        verification_context(
            unit,
            session,
            self.original.identity_for(source),
            self.target.identity(),
        )
    }

    pub(crate) fn separate_context_digest(
        &self,
        session: &Session,
        unit: &str,
        source: &str,
    ) -> String {
        let target_id = self.target.identity();
        let separate_original = ata_types::sides::SideIdentity {
            tool: target_id.tool.clone(),
            version: target_id.version.clone(),
            name: source.to_owned(),
            observations: Vec::new(),
        };
        verification_context(unit, session, separate_original, target_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replay(
        &mut self,
        unit: &str,
        revision: String,
        scenarios: &[Scenario],
        baseline: Option<&BaselineSet>,
        contract: Contract,
        capture: bool,
        hidden_ids: &BTreeSet<String>,
    ) -> ReplayOutcome {
        let run = self
            .target
            .run(unit.to_owned(), revision, scenarios.to_vec());
        let (status, full_records, public_records, reply) = match run {
            Ok(mut reply) => {
                let records = if capture {
                    record_texts(&mut reply, hidden_ids)
                        .map(|(full, public)| (Some(full), Some(public)))
                } else {
                    reply
                        .observations
                        .iter_mut()
                        .try_for_each(|record| record.take_received_canonical().map(drop))
                        .map(|()| (None, None))
                };
                match records {
                    Ok((full, public)) => (Ok(()), full, public, Some(reply)),
                    Err(err) => (
                        Err(format!("invalid target replay record: {err}")),
                        None,
                        None,
                        None,
                    ),
                }
            }
            Err(err) => (
                Err(format!("target.run: {}", err.message)),
                None,
                None,
                None,
            ),
        };
        let plan = combined_plan(baseline, &contract);
        if hidden_ids.is_empty() {
            let visible_report = self.comparator.compare(CompareRequest {
                plan,
                contract,
                reply,
            });
            ReplayOutcome {
                status,
                full_records,
                public_records,
                visible_report,
                hidden_report: None,
            }
        } else {
            let (visible_report, hidden_report) =
                self.compare_arms(plan, &contract, reply, hidden_ids);
            ReplayOutcome {
                status,
                full_records,
                public_records,
                visible_report,
                hidden_report: Some(hidden_report),
            }
        }
    }
}

/// Inputs without exactly one usable record per declared point in the reply.
fn unusable_inputs<'a>(scenarios: &'a [Scenario], reply: &ExecutionReply) -> BTreeSet<&'a str> {
    let mut received: BTreeMap<(&str, &str), Vec<&PointObservation>> = BTreeMap::new();
    for record in &reply.observations {
        received
            .entry((&record.scenario_id, &record.point))
            .or_default()
            .push(record);
    }
    scenarios
        .iter()
        .filter(|scenario| {
            let id = scenario.scenario_id.as_str();
            reply
                .failures
                .iter()
                .any(|failure| failure.scenario_id == id)
                || scenario.points().iter().any(|point| {
                    !matches!(
                        received.get(&(id, point.name.as_str())).map(Vec::as_slice),
                        Some([record]) if record.observation.has_exactly(&point.components)
                    )
                })
        })
        .map(|scenario| scenario.scenario_id.as_str())
        .collect()
}
