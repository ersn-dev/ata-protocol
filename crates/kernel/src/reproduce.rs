//! Reproduce and replay flow: re-run the original side against recorded baselines, replay
//! the target, compare visible/hidden arms, and bind the verification context digest.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{CompareReport, CompareRequest, ComparisonInForce};
use ata_types::contract::Contract;
use ata_types::json::{digest, is_digest};
use ata_types::scenario::{ExecutionReply, Scenario};
use ata_types::sealed::{BaselineKind, SealedEntry};
use ata_types::sides::{DiscoveredUnit, Recording};
use ata_types::state::{Event, ReproduceEvent, Session, StagedObject, verification_context};

use crate::context::Context;
use crate::gate::{eligible_ids, persisted_partition, record_text, record_texts};
use crate::plan;
use crate::plan::{
    combined_plan, combined_scenarios, stamp_baseline_kinds, validate_contract_for_unit,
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

impl Kernel {
    /// Reproduce a unit's baseline on the original side and append a signed `reproduce` event.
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
        let (b0, b0_digest, revealed, _) = ctx.effective_baseline(&unit)?;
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
        let (contract, _, _) = ctx.active_contract(
            &unit,
            self.target.default_compare(&discovered.source),
            self.target.default_may_differ(&discovered.source),
        )?;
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
        let mut original_observations_text: Option<String> = None;
        let mut sets = self.record_original(
            vec![discovered.clone()],
            Some(&mut original_observations_text),
        )?;
        let original = sets.pop().expect("one recording for one unit");
        if original.unit != b0.unit
            || original.revision != b0.revision
            || !original
                .scenarios
                .iter()
                .map(|scenario| &scenario.scenario_id)
                .eq(b0.scenarios.iter().map(|scenario| &scenario.scenario_id))
        {
            return Err(error(
                ErrorCode::SideFailure,
                "original recording does not reproduce the baseline",
            ));
        }
        if let Some(reason) = prerequisite_drift(&b0.required_commands, &original.required_commands)
        {
            return Err(error(ErrorCode::SideFailure, reason));
        }
        let reproduced = self.comparator.reproduce(CompareRequest {
            plan: plan::baseline_plan(&b0),
            contract: contract.clone(),
            reply: Some(ExecutionReply {
                observations: original.observations,
                failures: Vec::new(),
            }),
        });
        if !reproduced.complete() || !reproduced.no_mismatch() {
            return Err(error(
                ErrorCode::SideFailure,
                "original recording does not reproduce the baseline",
            ));
        }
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
            let (rev, mut reply) = self
                .original
                .run_scenarios(unit.clone(), discovered.source.clone(), rev_scenarios)
                .map_err(|err| side_failure("original.run_scenarios", err))?;
            if rev != b0.revision {
                return Err(error(
                    ErrorCode::SideFailure,
                    "original revision changed during baseline reproduction",
                ));
            }
            reply
                .observations
                .iter_mut()
                .try_for_each(|record| record.take_received_canonical().map(drop))
                .map_err(|err| {
                    error(
                        ErrorCode::SideFailure,
                        format!("invalid original replay record: {err}"),
                    )
                })?;
            let reproduced_rev = self.comparator.reproduce(CompareRequest {
                plan: plan::sealed_entries_plan(&revealed_reproduced),
                contract,
                reply: Some(reply),
            });
            if !reproduced_rev.complete() || !reproduced_rev.no_mismatch() {
                return Err(error(
                    ErrorCode::SideFailure,
                    "original recording does not reproduce revealed baseline scenarios",
                ));
            }
        }
        let obs_text = original_observations_text.unwrap_or_else(|| "[]".into());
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
            baseline_digest: b0_digest.clone(),
            original_revision: original_revision.clone(),
            fingerprints_digest: fingerprints_digest.clone(),
            original_observations_digest: original_observations_digest.clone(),
        };
        let log_event = ctx.tx.commit(Event::Reproduce(event), objects)?;
        Ok(ReproduceResponse {
            event: log_event,
            unit,
            baseline_digest: b0_digest,
            original_revision,
            fingerprints_digest,
            original_observations_digest,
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
        let (contract, source, _) = ctx.active_contract(
            unit,
            self.target.default_compare(&discovered.source),
            self.target.default_may_differ(&discovered.source),
        )?;
        let comparison_in_force = ComparisonInForce {
            settings: contract.compare,
            source,
        };
        let (b0, b0_digest, revealed, effective) = match ctx.ledger.record(unit) {
            Some(_) => {
                let (b0, b0_digest, revealed, effective) = ctx.effective_baseline(unit)?;
                (Some(b0), Some(b0_digest), revealed, Some(effective))
            }
            None if ctx.ledger.untrusted_record(unit) => return Err(unauthenticated_history()),
            None if ctx.history.recovery.is_some() => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!(
                        "no trusted baseline for {unit:?}; baseline-free verification is not eligible after recovery"
                    ),
                ));
            }
            None if contract.digest().is_some() && !contract.scenarios.is_empty() => {
                (None, None, Vec::new(), None)
            }
            None => {
                return Err(error(
                    ErrorCode::NotRecorded,
                    format!("no trusted baseline for {unit:?}"),
                ));
            }
        };
        validate_contract_for_unit(&contract, effective.as_ref())?;
        let scenarios = combined_scenarios(effective.as_ref(), &contract);
        let static_scenarios = combined_scenarios(b0.as_ref(), &contract);
        let hidden = if filter_for_agent {
            let tool_hidden = self
                .target
                .default_policy(&discovered.source)
                .and_then(|p| p.hidden_count)
                .unwrap_or(0);
            Self::resolve_agent_hidden(
                ctx,
                unit,
                b0_digest.as_deref(),
                &contract,
                &static_scenarios,
                tool_hidden,
            )?
        } else {
            AgentHidden::None
        };
        self.check_observations(&scenarios)?;
        let revision = self
            .target
            .prepare(unit.to_owned())
            .map_err(|err| side_failure("target.prepare", err))?;
        let metadata = metadata(b0_digest.as_deref(), &contract, &revision);
        let hidden_filter = match &hidden {
            AgentHidden::Partitioned(ids) => ids.clone(),
            _ => BTreeSet::new(),
        };
        let outcome = self.replay(
            unit,
            revision,
            &scenarios,
            effective.as_ref(),
            contract,
            false,
            &hidden_filter,
        );
        outcome
            .status
            .map_err(|err| error(ErrorCode::SideFailure, err))?;
        let mut report = match hidden {
            AgentHidden::None | AgentHidden::Partitioned(_) => outcome.visible_report,
            AgentHidden::Unpartitioned => CompareReport {
                arm_kind: "visible".into(),
                points: Vec::new(),
                unexpected: Vec::new(),
                failures: Vec::new(),
                unapplied: Vec::new(),
                warnings: Vec::new(),
            },
        };
        stamp_baseline_kinds(&mut report, &revealed);
        let errors_checked_by_kind_only = count_errors_checked_by_kind_only(
            &report,
            effective.as_ref(),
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
    pub(crate) fn resolve_agent_hidden(
        ctx: &Context,
        unit: &str,
        baseline_digest: Option<&str>,
        contract: &Contract,
        scenarios: &[Scenario],
        tool_hidden: u64,
    ) -> Result<AgentHidden, ApiError> {
        let policy = ctx.active_policy(unit)?;
        let hidden_count = if !policy.is_implicit() {
            policy.hidden_count
        } else {
            tool_hidden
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
                baseline_digest,
                &eligible_ids(scenarios),
                hidden_count,
            )? {
                Some(ids) => AgentHidden::Partitioned(ids),
                None => AgentHidden::Unpartitioned,
            },
        )
    }

    /// Run the original side and build candidate baseline sets, in request order.
    pub(crate) fn record_original(
        &mut self,
        units: Vec<DiscoveredUnit>,
        mut replay_records: Option<&mut Option<String>>,
    ) -> Result<Vec<BaselineSet>, ApiError> {
        let expected = units.clone();
        let recordings = self
            .original
            .record(units)
            .map_err(|err| side_failure("original.record", err))?;
        if recordings.len() != expected.len() {
            return Err(error(
                ErrorCode::SideFailure,
                "original.record did not return one recording per unit",
            ));
        }
        let mut prerequisites: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for recording in &recordings {
            if !prerequisites.contains_key(&recording.source) {
                let results = self
                    .original
                    .required_commands(&recording.source)
                    .map_err(|err| side_failure("original.required_commands", err))?;
                prerequisites.insert(recording.source.clone(), results);
            }
        }
        recordings
            .into_iter()
            .zip(expected)
            .map(|(recording, expected_unit)| {
                let Recording {
                    unit: recorded,
                    source: recorded_source,
                    revision,
                    mut scenarios,
                    mut reply,
                } = recording;
                if recorded != expected_unit.id {
                    return Err(error(
                        ErrorCode::SideFailure,
                        format!(
                            "original.record returned {recorded:?}, expected {:?}",
                            expected_unit.id
                        ),
                    ));
                }
                if recorded_source != expected_unit.source {
                    return Err(error(
                        ErrorCode::SideFailure,
                        format!(
                            "original.record returned source {recorded_source:?} for {:?}, expected {:?}",
                            expected_unit.id, expected_unit.source
                        ),
                    ));
                }
                if let Some(records) = replay_records.as_deref_mut() {
                    *records = Some(record_text(&mut reply).map_err(|err| {
                        error(
                            ErrorCode::SideFailure,
                            format!("invalid original replay record: {err}"),
                        )
                    })?);
                }
                // Stored baselines revalidate scenario ids while decoding. Side-supplied
                // scenarios can be mutated after decoding, so recheck before using them.
                for scenario in &mut scenarios {
                    let canonical = Scenario::from_body(std::mem::take(&mut scenario.body))
                        .map_err(|err| {
                            error(
                                ErrorCode::SideFailure,
                                format!("invalid original scenario: {err}"),
                            )
                        })?;
                    if canonical.scenario_id != scenario.scenario_id {
                        return Err(error(
                            ErrorCode::SideFailure,
                            format!(
                                "original scenario {} does not match its body digest",
                                scenario.scenario_id
                            ),
                        ));
                    }
                    *scenario = canonical;
                }
                self.check_observations(&scenarios)?;
                let required_commands = prerequisites[&expected_unit.source].clone();
                plan::build_baseline(
                    expected_unit.id,
                    expected_unit.source,
                    revision,
                    required_commands,
                    scenarios,
                    reply,
                )
                .map_err(|err| error(ErrorCode::SideFailure, err))
            })
            .collect()
    }

    pub(crate) fn check_observations(
        &self,
        scenarios: &[ata_types::scenario::Scenario],
    ) -> Result<(), ApiError> {
        let supported = self.target.identity().observations;
        for point in scenarios
            .iter()
            .flat_map(ata_types::scenario::Scenario::points)
        {
            if let Some(name) = point
                .components
                .iter()
                .find(|name| *name != "result" && !supported.contains(name))
            {
                return Err(error(
                    ErrorCode::UnsupportedObservation,
                    format!("target does not support observation {name:?}"),
                ));
            }
        }
        Ok(())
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

/// Why a reproduction's source prerequisite results differ from the ones the baseline set
/// records, naming each differing prerequisite; `None` when they agree.
pub(crate) fn prerequisite_drift(
    recorded: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> Option<String> {
    let mut reasons = Vec::new();
    for (name, stdout) in recorded {
        match current.get(name) {
            Some(now) if now == stdout => {}
            Some(_) => reasons.push(format!(
                "source prerequisite {name:?} printed other stdout than the baseline records"
            )),
            None => reasons.push(format!(
                "source prerequisite {name:?} recorded in the baseline was not checked"
            )),
        }
    }
    for name in current.keys().filter(|name| !recorded.contains_key(*name)) {
        reasons.push(format!(
            "source prerequisite {name:?} is not recorded in the baseline"
        ));
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}
