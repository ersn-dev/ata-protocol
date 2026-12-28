//! Recording flow: first baselines, added inputs, staged replacements and approved removals
//! (state-and-trust §5).

use std::collections::BTreeSet;

use ata_types::api::*;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{CompareRequest, Status};
use ata_types::contract::{Category, Contract, Rule};
use ata_types::json::digest;
use ata_types::scenario::{ExecutionReply, Scenario};
use ata_types::sides::{DiscoveredUnit, prerequisite_drift};
use ata_types::state::{Action, Event, Proposal, RecordEntry, RecordEvent, StagedObject};

use crate::context::{Baseline, Context, Remains, readable};
use crate::ledger::staged_object;
use crate::plan::{baseline_plan, subset, without};
use crate::reproduce::OriginalRun;
use crate::{Kernel, error, invalid, side_failure, unknown};

/// Why a baseline is stale while its unit's pool holds inputs nobody recorded.
pub(crate) const UNRECORDED_INPUTS: &str =
    "stale baseline: the scenario pool has inputs that are not recorded; `ata start` records them";

/// What recording one unit comes to.
enum Recorded {
    WithoutInputs,
    Unchanged,
    /// A publication that needs no further decision.
    Publish {
        entry: RecordEntry,
        /// The set, unless its proposal already stored it.
        object: Option<StagedObject>,
        added: Option<u64>,
    },
    Stage(Replacement),
}

/// A candidate that needs the user's approval.
struct Replacement {
    candidate: BaselineSet,
    replaces: Option<u64>,
    /// Which condition for keeping the active baseline failed.
    reason: String,
    /// How to settle it.
    advice: &'static str,
}

impl Kernel {
    pub(super) fn record_in(&mut self, request: RecordRequest) -> Result<RecordResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let units = match request.units {
            None => ctx
                .units(true)
                .into_iter()
                .filter(|unit| self.unsupported_reason(&ctx.session, unit).is_none())
                .collect(),
            Some(requested) => self.select_units(&ctx, requested)?,
        };
        for unit in &units {
            self.finish_interrupted(&mut ctx, &unit.id)?;
        }
        let recordings = units
            .iter()
            .map(|unit| self.record_unit(&mut ctx, unit))
            .collect::<Result<Vec<_>, _>>()?;
        let mut response = no_recordings();
        self.settle(&mut ctx, units, recordings, &mut response)?;
        Ok(response)
    }

    /// Record inputs that somebody gave, whether or not the unit has a baseline. They extend it
    /// as in `add_inputs`. The first baseline of a unit after a recovery is staged for the
    /// user's decision instead, and an approved one is published before anything is added.
    pub fn record_inputs(&mut self, request: AddInputsRequest) -> Result<RecordResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let (ids, inputs): (Vec<_>, Vec<_>) = request
            .units
            .into_iter()
            .map(|unit| (unit.unit, unit.scenarios))
            .unzip();
        let units = self.select_units(&ctx, ids)?;
        let mut response = no_recordings();
        for unit in &units {
            self.finish_interrupted(&mut ctx, &unit.id)?;
            if !needs_first_approval(&ctx, unit) {
                continue;
            }
            if let Some(approved) = self.approved_candidate(&ctx, unit)? {
                let recording = Recorded::Publish {
                    entry: self.approved_entry(&ctx, unit, approved)?,
                    object: None,
                    added: None,
                };
                self.settle(&mut ctx, vec![unit.clone()], vec![recording], &mut response)?;
                ctx.refresh()?;
            }
        }
        let mut recordings = Vec::with_capacity(units.len());
        for (unit, inputs) in units.iter().zip(inputs) {
            recordings.push(if needs_first_approval(&ctx, unit) {
                Recorded::Stage(self.first_from_given(&ctx, unit, inputs)?)
            } else {
                match self.add_unit_inputs(&ctx, unit, inputs)? {
                    (_, None) => Recorded::Unchanged,
                    (added, Some((entry, object))) => Recorded::Publish {
                        entry,
                        object: Some(object),
                        added: Some(added.added),
                    },
                }
            });
        }
        self.settle(&mut ctx, units, recordings, &mut response)?;
        Ok(response)
    }

    /// Every input whose result is known: the recorded ones and those that a gate revealed. For
    /// the runtime only: some can be hidden.
    pub fn known_inputs(&mut self, unit: &str) -> Result<Vec<Scenario>, ApiError> {
        let baseline = self.open()?.active_baseline(unit)?;
        Ok(baseline.map_or_else(Vec::new, |baseline| baseline.effective().scenarios))
    }

    /// Those of the `given` inputs, or of the unit's pool, that a recording would add. None of
    /// them can be a hidden one.
    pub fn inputs_to_record(
        &mut self,
        unit: &str,
        given: Option<Vec<Scenario>>,
    ) -> Result<Vec<Scenario>, ApiError> {
        let ctx = self.open()?;
        let unit = ctx.unit(unit)?;
        let active = ctx.active_baseline(&unit.id)?;
        if let Some(mut inputs) = given {
            inputs.retain(|input| {
                let id = &input.scenario_id;
                active.as_ref().is_none_or(|active| !active.knows(id))
            });
            return Ok(inputs);
        }
        let (contract, _, _) = self.contract_in_force(&ctx, &unit)?;
        let mut inputs = self.new_pool_inputs(&unit.id, &contract, active.as_ref())?;
        leave_out_requirements(&ctx, &unit, &mut inputs, &BTreeSet::new())?;
        Ok(inputs)
    }

    /// The contract by which a recording of `unit` compares two runs, as if `exclusions` waited
    /// for a decision too.
    pub fn contract_for_recording(
        &mut self,
        unit: &str,
        exclusions: Vec<Rule>,
    ) -> Result<Contract, ApiError> {
        let ctx = self.open()?;
        let unit = ctx.unit(unit)?;
        let mut contract = self.recording_contract(&ctx, &unit)?;
        contract.rules.extend(exclusions);
        drop_excluded_type_checks(&mut contract);
        Ok(contract)
    }

    /// Stage what needs a decision, publish the rest in one event, and add both to `response`.
    fn settle(
        &mut self,
        ctx: &mut Context,
        units: Vec<DiscoveredUnit>,
        recordings: Vec<Recorded>,
        response: &mut RecordResponse,
    ) -> Result<(), ApiError> {
        let mut entries = Vec::new();
        let mut objects = Vec::new();
        for (unit, recording) in units.into_iter().zip(recordings) {
            match recording {
                Recorded::WithoutInputs => response.without_inputs.push(unit.id),
                Recorded::Unchanged => {
                    // This call may just have published the approved baseline that holds them.
                    if !response.recorded.iter().any(|entry| entry.unit == unit.id) {
                        response.unchanged.push(unit.id);
                    }
                }
                Recorded::Publish {
                    entry,
                    object,
                    added,
                } => {
                    response.recorded.push(RecordedUnit {
                        unit: unit.id,
                        baseline_digest: entry.baseline_digest.clone(),
                        added,
                        proposal: entry.approval.clone(),
                    });
                    entries.push(entry);
                    objects.extend(object);
                }
                Recorded::Stage(replacement) => {
                    let mut pending = self.stage_replacement(ctx, unit.id.clone(), replacement)?;
                    let staged = ctx.ledger.proposal(&pending.proposal)?.proposal().clone();
                    let answer = self.accept_new(ctx, staged)?;
                    if answer.decision.is_none() {
                        pending.rejected_before = answer.rejected_before;
                        response.pending.push(pending);
                        continue;
                    }
                    let staged = answer.proposal;
                    entries.push(self.approved_entry(ctx, &unit, &staged)?);
                    response.recorded.push(RecordedUnit {
                        unit: pending.unit,
                        baseline_digest: pending.candidate_digest,
                        added: None,
                        proposal: Some(staged.id),
                    });
                }
            }
        }
        self.publish(ctx, entries, objects)
    }

    pub(super) fn add_inputs_in(
        &mut self,
        request: AddInputsRequest,
    ) -> Result<AddInputsResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let (ids, inputs): (Vec<_>, Vec<_>) = request
            .units
            .into_iter()
            .map(|unit| (unit.unit, unit.scenarios))
            .unzip();
        let units = self.select_units(&ctx, ids)?;
        for unit in &units {
            self.finish_interrupted(&mut ctx, &unit.id)?;
        }
        let mut response = AddInputsResponse { units: Vec::new() };
        let mut entries = Vec::new();
        let mut objects = Vec::new();
        for (unit, inputs) in units.iter().zip(inputs) {
            let (added, publication) = self.add_unit_inputs(&ctx, unit, inputs)?;
            response.units.push(added);
            if let Some((entry, object)) = publication {
                entries.push(entry);
                objects.push(object);
            }
        }
        self.publish(&mut ctx, entries, objects)?;
        Ok(response)
    }

    pub(super) fn propose_removal_in(
        &mut self,
        request: ProposeRemovalRequest,
    ) -> Result<ProposeResponse, ApiError> {
        let mut ctx = self.open()?;
        ctx.require_trusted()?;
        let discovered = ctx.unit(&request.unit)?;
        self.require_supported(&ctx.session, &discovered)?;
        self.finish_interrupted(&mut ctx, &request.unit)?;
        let baseline = ctx.baseline(&request.unit)?;
        let ids: BTreeSet<String> = request.scenario_ids.into_iter().collect();
        if ids.is_empty() {
            return Err(refusal(&request.unit, "the request names no input"));
        }
        for id in &ids {
            if !baseline.set.scenarios.iter().any(|s| s.scenario_id == *id) {
                return Err(refusal(
                    &request.unit,
                    if baseline.knows(id) {
                        format!(
                            "input {id} was revealed by a gate and cannot be removed; propose a contract rule for it instead"
                        )
                    } else {
                        format!("input {id} is not recorded")
                    },
                ));
            }
        }
        let ids: Vec<String> = ids.into_iter().collect();
        if without(&baseline.set, &ids).is_none() {
            return Err(refusal(
                &request.unit,
                "a removal must leave at least one recorded input",
            ));
        }
        let proposal = Proposal {
            id: ctx.ledger.next_id(),
            at: self.clock.now(),
            unit: request.unit,
            action: Action::RemoveInputs,
            candidate_digest: None,
            replaces: None,
            scenario_ids: Some(ids),
            root: Some(baseline.root),
            contract_digest: None,
            prior_contract_digest: None,
            policy_digest: None,
            prior_policy_digest: None,
            reason: request.reason,
        };
        ctx.tx
            .commit(Event::Propose(proposal.clone()), Vec::new())?;
        self.accept_new(&mut ctx, proposal)
    }

    /// Publish the unit's approved removal that has no `record` event yet. `decide` appends
    /// both events; when it was interrupted between them, the next command that writes to the
    /// unit starts here.
    pub(super) fn complete_removal(&self, ctx: &mut Context, unit: &str) -> Result<(), ApiError> {
        let Some(approved) = ctx.ledger.approved(unit, Action::RemoveInputs).next() else {
            return Ok(());
        };
        if ctx.damaged_baseline(unit)?.is_some() {
            // Only a replacement can follow; `record_over_damage` leaves these inputs out.
            return Ok(());
        }
        let approval = approved.id.clone();
        let ids = approved
            .scenario_ids
            .as_deref()
            .expect("a removal lists inputs");
        let kept = without(&ctx.baseline(unit)?.set, ids)
            .ok_or_else(|| invalid("an approved removal does not fit the active baseline"))?;
        let (entry, object) = publication(&kept, Some(approval));
        self.publish(ctx, vec![entry], vec![object])?;
        ctx.refresh()
    }

    /// Inputs of the unit's pool that a recording would add: neither recorded, revealed,
    /// removed, nor new requirements of the active contract (state-and-trust §5.3).
    pub(super) fn new_pool_inputs(
        &mut self,
        unit: &str,
        contract: &Contract,
        baseline: Option<&Baseline>,
    ) -> Result<Vec<Scenario>, ApiError> {
        let mut inputs = self
            .original
            .pool(unit.to_owned())
            .map_err(|err| side_failure("original.pool", err))?;
        inputs.retain(|input| {
            let id = &input.scenario_id;
            !contract.scenarios.iter().any(|s| s.scenario_id == *id)
                && baseline.is_none_or(|baseline| !baseline.knows(id) && !baseline.removed(id))
        });
        Ok(inputs)
    }

    /// Why inputs of the unit's pool make its active baseline stale; `None` when none do.
    pub(super) fn unrecorded_inputs(
        &mut self,
        ctx: &Context,
        baseline: &Baseline,
    ) -> Result<Option<String>, ApiError> {
        let unit = &baseline.set.unit;
        let (contract, _, _) = ctx.active_contract(unit, None, Vec::new())?;
        let inputs = self.new_pool_inputs(unit, &contract, Some(baseline))?;
        if inputs.is_empty() {
            return Ok(None);
        }
        let undecided = ctx.undecided_requirements(unit)?;
        let waits_for = inputs
            .iter()
            .map(|input| undecided.proposals.get(&input.scenario_id))
            .collect::<Option<Vec<_>>>();
        Ok(Some(match (waits_for.as_deref(), undecided.unknown()) {
            (Some([proposal, ..]), _) => format!(
                "stale baseline: contract proposal {proposal}, which nobody has decided, declares an input of the scenario pool a new requirement"
            ),
            (_, Some(unknown)) => format!(
                "stale baseline: the scenario pool has inputs that are not recorded; {unknown}"
            ),
            _ => UNRECORDED_INPUTS.into(),
        }))
    }

    /// The supported units with these distinct ids, in request order.
    fn select_units(
        &self,
        ctx: &Context,
        requested: Vec<String>,
    ) -> Result<Vec<DiscoveredUnit>, ApiError> {
        let known = ctx.units(true);
        let mut selected: Vec<DiscoveredUnit> = Vec::with_capacity(requested.len());
        for id in requested {
            if selected.iter().any(|unit| unit.id == id) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!("duplicate requested unit {id:?}"),
                ));
            }
            let unit = known
                .iter()
                .find(|unit| unit.id == id)
                .ok_or_else(|| unknown(&id))?;
            self.require_supported(&ctx.session, unit)?;
            selected.push(unit.clone());
        }
        Ok(selected)
    }

    /// Append one `record` event for all entries; nothing for none.
    fn publish(
        &self,
        ctx: &mut Context,
        entries: Vec<RecordEntry>,
        objects: Vec<StagedObject>,
    ) -> Result<(), ApiError> {
        if !entries.is_empty() {
            let event = RecordEvent {
                at: self.clock.now(),
                baselines: entries,
            };
            ctx.tx.commit(Event::Record(event), objects)?;
        }
        Ok(())
    }

    fn stage_replacement(
        &self,
        ctx: &mut Context,
        unit: String,
        replacement: Replacement,
    ) -> Result<PendingUnit, ApiError> {
        let object = staged(&replacement.candidate);
        let candidate_digest = object.digest.clone();
        // A pending proposal whose candidate is lost can be neither reviewed nor decided.
        let reviewable = readable(ctx.baseline_set(&candidate_digest))?.is_some();
        let proposal = match ctx.ledger.pending_rerecord(&unit, &candidate_digest) {
            Some(pending) if reviewable => pending.id.clone(),
            _ => {
                let id = ctx.ledger.next_id();
                let proposal = Proposal {
                    id: id.clone(),
                    at: self.clock.now(),
                    unit: unit.clone(),
                    action: Action::ReRecord,
                    candidate_digest: Some(candidate_digest.clone()),
                    replaces: Some(replacement.replaces),
                    scenario_ids: None,
                    root: None,
                    contract_digest: None,
                    prior_contract_digest: None,
                    policy_digest: None,
                    prior_policy_digest: None,
                    reason: replacement.reason.clone(),
                };
                ctx.tx.commit(Event::Propose(proposal), vec![object])?;
                ctx.refresh()?;
                id
            }
        };
        Ok(PendingUnit {
            unit,
            proposal,
            candidate_digest,
            reason: format!("{}; {}", replacement.reason, replacement.advice),
            rejected_before: None,
        })
    }

    fn record_unit(
        &mut self,
        ctx: &mut Context,
        unit: &DiscoveredUnit,
    ) -> Result<Recorded, ApiError> {
        if let Some(approved) = self.approved_candidate(ctx, unit)? {
            return Ok(Recorded::Publish {
                entry: self.approved_entry(ctx, unit, approved)?,
                object: None,
                added: None,
            });
        }
        let contract = self.recording_contract(ctx, unit)?;
        if let Some(remains) = ctx.damaged_baseline(&unit.id)? {
            let lost = remains.set.is_none().then(|| remains.digest.clone());
            let replacement = self.record_over_damage(ctx, unit, remains, &contract)?;
            let object = staged(&replacement.candidate);
            if lost.as_ref() == Some(&object.digest) {
                // The original gave back the exact set that was lost, so nothing changes.
                ctx.tx.store_objects(vec![object])?;
                return self.record_unit(ctx, unit);
            }
            return Ok(Recorded::Stage(replacement));
        }
        let active = ctx.active_baseline(&unit.id)?;
        let (mut new, unrecorded, left_out_active) = if active.is_none() {
            let mut inputs = self
                .original
                .pool(unit.id.clone())
                .map_err(|err| side_failure("original.pool", err))?;
            let total = inputs.len();
            inputs.retain(|input| {
                !contract
                    .scenarios
                    .iter()
                    .any(|s| s.scenario_id == input.scenario_id)
            });
            let left_out_active = total - inputs.len();
            (inputs, total, left_out_active)
        } else {
            let inputs = self.new_pool_inputs(&unit.id, &contract, active.as_ref())?;
            let total = inputs.len();
            (inputs, total, 0)
        };
        let before_undecided = new.len();
        leave_out_requirements(ctx, unit, &mut new, &BTreeSet::new())?;
        let left_out_undecided = before_undecided - new.len();
        let left_out = left_out_active + left_out_undecided;
        let new = canonical_pool(unit, new)?;
        let Some(active) = active else {
            if new.is_empty() {
                return Ok(Recorded::WithoutInputs);
            }
            let set = self.record_new(unit, new, &contract)?.set;
            return Ok(if ctx.history.recovery.is_some() {
                let known = known_before_recovery(ctx, unit)?;
                let mut reason = FIRST_AFTER_RECOVERY.to_owned();
                if left_out > 0 {
                    let why = match (left_out_active > 0, left_out_undecided > 0) {
                        (true, true) => "the active contract or a contract that nobody has decided",
                        (true, false) => "the active contract",
                        (false, true) => "a contract that nobody has decided",
                        (false, false) => unreachable!(),
                    };
                    reason.push_str(&format!(
                        "; {left_out} of {unrecorded} inputs of the scenario pool are left out, because {why} declares them new requirements"
                    ));
                }
                Recorded::Stage(Replacement {
                    reason: with_dropped(reason, &known, &set),
                    candidate: set,
                    replaces: None,
                    advice: NEEDS_APPROVAL,
                })
            } else {
                // Whoever proposed the contract chose which inputs are left, so none of them
                // may count as one that the kernel can hide.
                let (entry, object) = if left_out > 0 {
                    first_inputs(&set)
                } else {
                    publication(&set, None)
                };
                Recorded::Publish {
                    entry,
                    object: Some(object),
                    added: None,
                }
            });
        };
        let mut scenarios = active.set.scenarios.clone();
        scenarios.extend(new.iter().cloned());
        let named = scenario_ids(&new);
        self.require_supported_inputs(unit, &scenarios, &named)?;
        let first = self.run_unchanged(unit, scenarios.clone(), &named)?;
        let changes = self.changes(unit, &active.set, &first, &contract);
        if !changes.is_empty() {
            let second = self.run_unchanged(unit, scenarios, &named)?;
            self.require_stable(unit, &first.set, &second.set, &contract, &named)?;
            return Ok(Recorded::Stage(Replacement {
                reason: with_dropped(
                    changes.join("; "),
                    &scenario_ids(&active.effective().scenarios),
                    &first.set,
                ),
                candidate: first.set,
                replaces: Some(active.seq),
                advice: "restoring the original settles this without a decision, and until the user approves the change the recorded baseline stays in force",
            }));
        }
        if new.is_empty() {
            return Ok(Recorded::Unchanged);
        }
        let added = new.len() as u64;
        let recorded = subset(&first.set, |id| !active.knows(id));
        let second = self.run_unchanged(unit, new, &named)?;
        self.require_stable(unit, &recorded, &second.set, &contract, &named)?;
        let (entry, object) = extension(active, recorded)?;
        Ok(Recorded::Publish {
            entry,
            object: Some(object),
            added: Some(added),
        })
    }

    /// Stage a replacement for a baseline that cannot be read in full: its inputs, as far as
    /// they can be read, and those of the pool.
    fn record_over_damage(
        &mut self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        remains: Remains,
        contract: &Contract,
    ) -> Result<Replacement, ApiError> {
        let removed = ctx.ledger.active(&unit.id).map(|active| &active.removed);
        let removing: Vec<&String> = ctx
            .ledger
            .approved(&unit.id, Action::RemoveInputs)
            .flat_map(|approved| approved.scenario_ids.iter().flatten())
            .collect();
        let set_known = remains.set.is_some();
        let revealed = remains.revealed.iter().map(|e| &e.scenario.scenario_id);
        let known: BTreeSet<String> = remains
            .inputs
            .iter()
            .chain(revealed)
            .filter(|id| !removing.contains(id))
            .cloned()
            .collect();
        let former = remains.set.clone().or(remains.root_set);
        let mut scenarios = remains.set.map_or_else(Vec::new, |set| set.scenarios);
        scenarios.retain(|scenario| !removing.contains(&&scenario.scenario_id));
        let mut new = self.new_pool_inputs(&unit.id, contract, None)?;
        new.retain(|input| {
            let id = &input.scenario_id;
            !removing.contains(&id)
                && !removed.is_some_and(|removed| removed.contains(id))
                && !scenarios.iter().any(|s| s.scenario_id == *id)
                && !remains
                    .revealed
                    .iter()
                    .any(|entry| entry.scenario.scenario_id == *id)
        });
        leave_out_requirements(ctx, unit, &mut new, &known)?;
        let mut new = canonical_pool(unit, new)?;
        // Without the set, any pool input can be a recorded one, and so a hidden one.
        let named = if set_known {
            scenario_ids(&new)
        } else {
            BTreeSet::new()
        };
        scenarios.append(&mut new);
        if scenarios.is_empty() {
            let pin = match ctx.session.is_snapshotted() {
                true => ", let a person run `ata snapshot` in a terminal, which pins that file,",
                false => "",
            };
            return Err(refusal(
                &unit.id,
                format!(
                    "its recorded baseline cannot be read and its scenario pool has no inputs. Restore the lost files in `.ata/objects/`, for example from Git, then run `ata start`. If they are gone, put scenario records in the pool file of the manifest{pin} and run `ata start` then, which asks for a new baseline"
                ),
            ));
        }
        self.require_supported_inputs(unit, &scenarios, &named)?;
        let first = self.run_unchanged(unit, scenarios.clone(), &named)?;
        let second = self.run_unchanged(unit, scenarios, &named)?;
        self.require_stable(unit, &first.set, &second.set, contract, &named)?;
        let mut reason =
            "the recorded baseline cannot be read, because part of it is missing or damaged"
                .to_owned();
        let changes = match &former {
            Some(former) => {
                let rerun = scenario_ids(&first.set.scenarios);
                let former = subset(former, |id| rerun.contains(id));
                self.changes(unit, &former, &first, contract)
            }
            None => vec!["whether the original changed as well cannot be told".into()],
        };
        for change in &changes {
            reason.push_str("; ");
            reason.push_str(change);
        }
        Ok(Replacement {
            reason: with_dropped(reason, &known, &first.set),
            candidate: first.set,
            replaces: Some(remains.seq),
            advice: if changes.is_empty() {
                "restoring the lost files settles this without a decision, and until then or until the user approves the replacement no gate can pass"
            } else {
                "restoring the lost files settles the damage and restoring the original settles a change of it, both without a decision, and until then or until the user approves the replacement no gate can pass"
            },
        })
    }

    /// The candidate for the first baseline of a unit after a recovery, from given inputs.
    fn first_from_given(
        &mut self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        inputs: Vec<Scenario>,
    ) -> Result<Replacement, ApiError> {
        if inputs.is_empty() {
            return Err(refusal(&unit.id, "the request names no input"));
        }
        let mut distinct = BTreeSet::new();
        let mut new = canonical(inputs).map_err(|reason| refusal(&unit.id, reason))?;
        new.retain(|input| distinct.insert(input.scenario_id.clone()));
        let contract = self.recording_contract(ctx, unit)?;
        refuse_requirements(ctx, unit, &new, &contract)?;
        if self.pool_would_record(ctx, unit, &contract)? {
            return Err(refusal(&unit.id, POOL_FIRST_AFTER_RECOVERY));
        }
        let set = self.record_new(unit, new, &contract)?.set;
        let reason = format!(
            "{FIRST_AFTER_RECOVERY}, from {} given inputs",
            set.scenarios.len()
        );
        Ok(Replacement {
            reason: with_dropped(reason, &known_before_recovery(ctx, unit)?, &set),
            candidate: set,
            replaces: None,
            advice: NEEDS_APPROVAL,
        })
    }

    /// Whether the unit's pool holds an input that a first recording would take.
    fn pool_would_record(
        &mut self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        contract: &Contract,
    ) -> Result<bool, ApiError> {
        let mut pool = self.new_pool_inputs(&unit.id, contract, None)?;
        leave_out_requirements(ctx, unit, &mut pool, &BTreeSet::new())?;
        Ok(!pool.is_empty())
    }

    fn add_unit_inputs(
        &mut self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        inputs: Vec<Scenario>,
    ) -> Result<(AddedInputs, Option<(RecordEntry, StagedObject)>), ApiError> {
        let refuse = |reason: &str| refusal(&unit.id, reason);
        if inputs.is_empty() {
            return Err(refuse("the request names no input"));
        }
        let requested = inputs.len();
        let active = ctx.active_baseline(&unit.id)?;
        let mut distinct = BTreeSet::new();
        let mut new = canonical(inputs).map_err(|reason| refuse(&reason))?;
        new.retain(|input| {
            active
                .as_ref()
                .is_none_or(|active| !active.knows(&input.scenario_id))
                && distinct.insert(input.scenario_id.clone())
        });
        let added = new.len() as u64;
        let response = |baseline_digest: String| AddedInputs {
            unit: unit.id.clone(),
            baseline_digest,
            added,
            known: requested as u64 - added,
        };
        if let Some(active) = &active
            && new.is_empty()
        {
            return Ok((response(active.digest.clone()), None));
        }
        let contract = self.recording_contract(ctx, unit)?;
        refuse_requirements(ctx, unit, &new, &contract)?;
        if let Some(approved) = self.approved_candidate(ctx, unit)? {
            return Err(refuse(&format!(
                "approved proposal {} is not published yet; run `ata start --again` first, which publishes it without another decision",
                approved.id
            )));
        }
        if active.is_none() {
            let has_pool = self.pool_would_record(ctx, unit, &contract)?;
            if ctx.history.recovery.is_some() {
                return Err(refuse(if has_pool {
                    POOL_FIRST_AFTER_RECOVERY
                } else {
                    "the first baseline after a recovery needs the user's approval, and the scenario pool has no inputs. Run `ata start --inputs FILE`, which asks the user"
                }));
            }
            if has_pool {
                return Err(refuse(
                    "its scenario pool has inputs that are not recorded; run `ata start` first",
                ));
            }
        }
        if let Some(active) = &active {
            // Refuse before running anything when the original is already another one.
            let revision = self.original_revision(unit)?;
            require_same_original(unit, &active.set, &revision)?;
        }
        let run = self.record_new(unit, new, &contract)?;
        let (entry, object) = match active {
            Some(active) => {
                require_same_original(unit, &active.set, &run.set.revision)?;
                if let Some(drift) =
                    prerequisite_drift(&active.set.required_commands, &run.prerequisites)
                {
                    return Err(other_original(unit, &drift));
                }
                extension(active, run.set)?
            }
            None => first_inputs(&run.set),
        };
        Ok((
            response(entry.baseline_digest.clone()),
            Some((entry, object)),
        ))
    }

    /// The approved replacement that the next recording publishes as reviewed. A candidate is
    /// stale while the original is not the one it was recorded from, or when it holds an input
    /// whose removal the user approved since.
    fn approved_candidate<'a>(
        &mut self,
        ctx: &'a Context,
        unit: &DiscoveredUnit,
    ) -> Result<Option<&'a Proposal>, ApiError> {
        let mut revision = None;
        let removing: BTreeSet<&String> = ctx
            .ledger
            .approved(&unit.id, Action::RemoveInputs)
            .flat_map(|approved| approved.scenario_ids.iter().flatten())
            .collect();
        for approved in ctx.ledger.approved(&unit.id, Action::ReRecord) {
            // A lost candidate cannot be published; the next recording stages another.
            let Some(candidate) = readable(ctx.baseline_set(staged_object(approved)))? else {
                continue;
            };
            if candidate
                .scenarios
                .iter()
                .any(|scenario| removing.contains(&scenario.scenario_id))
            {
                continue;
            }
            if revision.is_none() {
                revision = Some(self.original_revision(unit)?);
            }
            if revision.as_ref() == Some(&candidate.revision)
                && candidate.source.as_ref() == Some(&unit.source)
            {
                return Ok(Some(approved));
            }
        }
        Ok(None)
    }

    /// The entry that publishes the candidate of an approved replacement. The first baseline of a
    /// unit after a recovery counts as added unless it holds exactly the inputs of the pool:
    /// whoever gave or chose its inputs knows them, so none may count as one that can be hidden.
    fn approved_entry(
        &mut self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        approved: &Proposal,
    ) -> Result<RecordEntry, ApiError> {
        let mut entry = RecordEntry {
            unit: unit.id.clone(),
            source: Some(unit.source.clone()),
            baseline_digest: staged_object(approved).to_owned(),
            approval: Some(approved.id.clone()),
            extends: None,
            added: None,
        };
        if approved.replaces == Some(None) {
            let pool = self
                .original
                .pool(unit.id.clone())
                .map_err(|err| side_failure("original.pool", err))?;
            let candidate = ctx.baseline_set(&entry.baseline_digest)?;
            if scenario_ids(&candidate.scenarios) != scenario_ids(&pool) {
                entry.extends = Some(None);
                entry.added = Some(recording_order(&candidate.scenarios));
            }
        }
        Ok(entry)
    }

    fn original_revision(&mut self, unit: &DiscoveredUnit) -> Result<String, ApiError> {
        self.original
            .revision(unit.id.clone(), unit.source.clone())
            .map_err(|err| side_failure("original.revision", err))
    }

    /// Record inputs for the first time: the first of two runs that agree.
    fn record_new(
        &mut self,
        unit: &DiscoveredUnit,
        inputs: Vec<Scenario>,
        contract: &Contract,
    ) -> Result<OriginalRun, ApiError> {
        let named = scenario_ids(&inputs);
        self.require_supported_inputs(unit, &inputs, &named)?;
        let first = self.run_unchanged(unit, inputs.clone(), &named)?;
        let second = self.run_unchanged(unit, inputs, &named)?;
        self.require_stable(unit, &first.set, &second.set, contract, &named)?;
        Ok(first)
    }

    fn require_supported_inputs(
        &self,
        unit: &DiscoveredUnit,
        inputs: &[Scenario],
        new: &BTreeSet<String>,
    ) -> Result<(), ApiError> {
        let mut unsupported = BTreeSet::new();
        let mut components = BTreeSet::new();
        for input in inputs {
            if let Some(component) = self.unsupported_component(input) {
                unsupported.insert(input.scenario_id.as_str());
                components.insert(component);
            }
        }
        if unsupported.is_empty() {
            return Ok(());
        }
        let components: Vec<String> = components.into_iter().collect();
        Err(error(
            ErrorCode::UnsupportedObservation,
            format!(
                "unit {:?}: the target does not support {} of {}",
                unit.id,
                components.join(", "),
                self.name_inputs(&unsupported, new)
            ),
        ))
    }

    /// One run during which the original did not change. `new` as in `run_original`.
    fn run_unchanged(
        &mut self,
        unit: &DiscoveredUnit,
        scenarios: Vec<Scenario>,
        new: &BTreeSet<String>,
    ) -> Result<OriginalRun, ApiError> {
        let run = self
            .run_original(unit, scenarios, new, None)
            .map_err(|err| error(err.code, format!("unit {:?}: {}", unit.id, err.message)))?;
        if self.original_revision(unit)? != run.set.revision {
            return Err(changed_while_recording(unit));
        }
        Ok(run)
    }

    /// The contract in force with what undecided proposals exclude or check by type only, for
    /// comparing runs of the original while recording. No comparison or gate uses these rules.
    fn recording_contract(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
    ) -> Result<Contract, ApiError> {
        let (mut contract, _, _) = self.contract_in_force(ctx, unit)?;
        for proposal in ctx.ledger.undecided() {
            if proposal.unit == unit.id
                && proposal.action == Action::SetContract
                && let Some(candidate) = readable(ctx.contract_object(staged_object(proposal)))?
            {
                let mut rules = candidate.rules;
                rules.retain(|rule| {
                    matches!(rule.category, Category::Excluded | Category::MatchType)
                });
                contract.rules.append(&mut rules);
            }
        }
        drop_excluded_type_checks(&mut contract);
        Ok(contract)
    }

    /// Refuse results that a second run does not reproduce: they would fail every later gate.
    fn require_stable(
        &self,
        unit: &DiscoveredUnit,
        first: &BaselineSet,
        second: &BaselineSet,
        contract: &Contract,
        new: &BTreeSet<String>,
    ) -> Result<(), ApiError> {
        if second.revision != first.revision {
            return Err(changed_while_recording(unit));
        }
        let unstable = self.not_reproduced(first, second, contract);
        if unstable.is_empty() {
            return Ok(());
        }
        let unstable = unstable.iter().map(String::as_str).collect();
        Err(refusal(
            &unit.id,
            format!(
                "two runs on the original gave different results for {}; nothing was recorded",
                self.name_inputs(&unstable, new)
            ),
        ))
    }

    /// Scenarios of `recorded` whose records `rerun` does not reproduce (verification §4.3).
    fn not_reproduced(
        &self,
        recorded: &BaselineSet,
        rerun: &BaselineSet,
        contract: &Contract,
    ) -> BTreeSet<String> {
        let ids: BTreeSet<&str> = recorded
            .scenarios
            .iter()
            .map(|s| s.scenario_id.as_str())
            .collect();
        let observations = rerun
            .observations
            .iter()
            .filter(|record| ids.contains(record.scenario_id.as_str()))
            .cloned()
            .collect();
        self.comparator
            .reproduce(CompareRequest {
                plan: baseline_plan(recorded),
                contract: contract.clone(),
                reply: Some(ExecutionReply {
                    observations,
                    failures: Vec::new(),
                }),
            })
            .points
            .into_iter()
            .filter(|point| point.verdict() >= Status::Mismatch)
            .map(|point| point.scenario_id)
            .collect()
    }

    /// Why a recording does not keep the active baseline; empty when it does. An agent sees
    /// this text, so it names no scenario and quotes no digest.
    fn changes(
        &self,
        unit: &DiscoveredUnit,
        active: &BaselineSet,
        run: &OriginalRun,
        contract: &Contract,
    ) -> Vec<String> {
        let mut changes = Vec::new();
        if let Some(source) = &active.source
            && *source != unit.source
        {
            changes.push(format!(
                "the unit's source changed from {source:?} to {:?}",
                unit.source
            ));
        }
        if run.set.revision != active.revision {
            changes.push("the original changed since it was recorded".into());
        }
        changes.extend(prerequisite_drift(
            &active.required_commands,
            &run.prerequisites,
        ));
        let changed = self.not_reproduced(active, &run.set, contract).len();
        if changed > 0 {
            changes.push(format!(
                "{changed} of {} recorded inputs have another result on the original",
                active.scenarios.len()
            ));
        }
        changes
    }
}

/// Drop each `match-type` rule inside what another rule excludes. One contract cannot hold both,
/// but the rules of several proposals can meet while recording, and the exclusion asks for less.
fn drop_excluded_type_checks(contract: &mut Contract) {
    let (exclusions, mut rules): (Vec<_>, Vec<_>) = std::mem::take(&mut contract.rules)
        .into_iter()
        .partition(|rule| rule.category == Category::Excluded);
    rules.retain(|rule| {
        rule.category != Category::MatchType
            || !exclusions.iter().any(|exclusion| {
                (exclusion.scenario.is_none() || exclusion.scenario == rule.scenario)
                    && exclusion.path.covers(&rule.path)
            })
    });
    rules.extend(exclusions);
    contract.rules = rules;
}

const FIRST_AFTER_RECOVERY: &str = "first baseline publication in this unit after recovery";
const NEEDS_APPROVAL: &str = "it needs the user's approval";
const POOL_FIRST_AFTER_RECOVERY: &str =
    "the first baseline after a recovery needs the user's approval; run `ata start` first";

fn no_recordings() -> RecordResponse {
    RecordResponse {
        recorded: Vec::new(),
        pending: Vec::new(),
        unchanged: Vec::new(),
        without_inputs: Vec::new(),
    }
}

/// Whether the unit has no trusted baseline yet and a recovery makes its first one need approval.
fn needs_first_approval(ctx: &Context, unit: &DiscoveredUnit) -> bool {
    ctx.history.recovery.is_some() && ctx.ledger.active(&unit.id).is_none()
}

/// The inputs that the history before a recovery recorded or removed, as far as it can be read.
fn known_before_recovery(
    ctx: &Context,
    unit: &DiscoveredUnit,
) -> Result<BTreeSet<String>, ApiError> {
    let removed = ctx.untrusted_removals(&unit.id);
    let mut known: BTreeSet<String> = removed.into_iter().cloned().collect();
    if let Some(address) = ctx.ledger.untrusted_record(&unit.id)
        && let Some(former) = readable(ctx.baseline_set(address))?
    {
        known.extend(scenario_ids(&former.scenarios));
    }
    Ok(known)
}

/// `reason` with the number of `known` inputs that `candidate` lacks, if any. It names none,
/// since an agent reads it.
fn with_dropped(mut reason: String, known: &BTreeSet<String>, candidate: &BaselineSet) -> String {
    match known
        .difference(&scenario_ids(&candidate.scenarios))
        .count()
    {
        0 => {}
        1 => reason.push_str("; 1 known input would no longer be compared"),
        n => reason.push_str(&format!("; {n} known inputs would no longer be compared")),
    }
    reason
}

fn publication(set: &BaselineSet, approval: Option<String>) -> (RecordEntry, StagedObject) {
    let object = staged(set);
    let entry = RecordEntry {
        unit: set.unit.clone(),
        source: set.source.clone(),
        baseline_digest: object.digest.clone(),
        approval,
        extends: None,
        added: None,
    };
    (entry, object)
}

/// The first baseline of a unit whose inputs somebody chose, so that none can be hidden.
fn first_inputs(set: &BaselineSet) -> (RecordEntry, StagedObject) {
    let (mut entry, object) = publication(set, None);
    entry.extends = Some(None);
    entry.added = Some(recording_order(&set.scenarios));
    (entry, object)
}

/// Extend the active baseline with the records of new inputs. Readers rely on the signed
/// entry, so the set is checked here in full: it must begin with the active set, unchanged.
fn extension(active: Baseline, new: BaselineSet) -> Result<(RecordEntry, StagedObject), ApiError> {
    let added = recording_order(&new.scenarios);
    let new_ids = scenario_ids(&new.scenarios);
    let kept = active.set.scenarios.len();
    let set = extended(active.set, new);
    let prefix = subset(&set, |id| !new_ids.contains(id));
    if prefix.scenarios.len() != kept || prefix.digest() != active.digest {
        return Err(invalid("an addition would change the active baseline"));
    }
    let (mut entry, object) = publication(&set, None);
    entry.extends = Some(Some(active.digest));
    entry.added = Some(added);
    Ok((entry, object))
}

fn recording_order(scenarios: &[Scenario]) -> Vec<String> {
    scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.clone())
        .collect()
}

fn scenario_ids(scenarios: &[Scenario]) -> BTreeSet<String> {
    scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.clone())
        .collect()
}

fn staged(set: &BaselineSet) -> StagedObject {
    let text = set.to_canonical();
    StagedObject::text(digest(&text), text)
}

/// The active set followed by the new inputs and their records.
fn extended(mut active: BaselineSet, new: BaselineSet) -> BaselineSet {
    active.scenarios.extend(new.scenarios);
    active.observations.extend(new.observations);
    active
}

fn canonical_pool(unit: &DiscoveredUnit, inputs: Vec<Scenario>) -> Result<Vec<Scenario>, ApiError> {
    canonical(inputs).map_err(|reason| {
        error(
            ErrorCode::SideFailure,
            format!("unit {:?}: invalid pool: {reason}", unit.id),
        )
    })
}

/// Scenarios with canonical bodies and the provenance they came with. Callers can change a
/// scenario after decoding it, so its id is checked again before it becomes evidence.
fn canonical(scenarios: Vec<Scenario>) -> Result<Vec<Scenario>, String> {
    scenarios
        .into_iter()
        .map(|scenario| {
            let canonical = Scenario::from_body(scenario.body)
                .map_err(|err| format!("scenario {}: {err}", scenario.scenario_id))?;
            if canonical.scenario_id != scenario.scenario_id {
                return Err(format!(
                    "scenario {} does not match its body digest",
                    scenario.scenario_id
                ));
            }
            Ok(Scenario {
                provenance: scenario.provenance,
                ..canonical
            })
        })
        .collect()
}

/// Leave out the pool inputs that an undecided contract declares new requirements. Refuses
/// when that cannot be told of an input that is not among the `recorded` ones.
fn leave_out_requirements(
    ctx: &Context,
    unit: &DiscoveredUnit,
    inputs: &mut Vec<Scenario>,
    recorded: &BTreeSet<String>,
) -> Result<(), ApiError> {
    let undecided = ctx.undecided_requirements(&unit.id)?;
    inputs.retain(|input| !undecided.proposals.contains_key(&input.scenario_id));
    match undecided.unknown() {
        Some(unknown) if inputs.iter().any(|i| !recorded.contains(&i.scenario_id)) => {
            Err(refusal(&unit.id, unknown))
        }
        _ => Ok(()),
    }
}

/// The user decides the expected result of a new requirement; a recording must not take its
/// place without approval.
fn refuse_requirements(
    ctx: &Context,
    unit: &DiscoveredUnit,
    inputs: &[Scenario],
    contract: &Contract,
) -> Result<(), ApiError> {
    let undecided = ctx.undecided_requirements(&unit.id)?;
    for input in inputs {
        let id = &input.scenario_id;
        if contract.scenarios.iter().any(|s| s.scenario_id == *id) {
            return Err(refusal(
                &unit.id,
                format!("input {id} is a new requirement of the active contract"),
            ));
        }
        if let Some(proposal) = undecided.proposals.get(id) {
            return Err(refusal(
                &unit.id,
                format!(
                    "input {id} is a new requirement in contract proposal {proposal}, which nobody has decided"
                ),
            ));
        }
    }
    match undecided.unknown() {
        Some(unknown) if !inputs.is_empty() => Err(refusal(&unit.id, unknown)),
        _ => Ok(()),
    }
}

/// A new input must take its expected result from the original that the recorded ones did.
fn require_same_original(
    unit: &DiscoveredUnit,
    active: &BaselineSet,
    revision: &str,
) -> Result<(), ApiError> {
    if active.source.as_ref().is_some_and(|s| *s != unit.source) {
        return Err(other_original(
            unit,
            "the unit's source changed since it was recorded",
        ));
    }
    if active.revision != revision {
        return Err(other_original(
            unit,
            "the original changed since it was recorded",
        ));
    }
    Ok(())
}

fn other_original(unit: &DiscoveredUnit, change: &str) -> ApiError {
    refusal(
        &unit.id,
        format!(
            "{change}; restore it to add inputs, or run `ata start --again` to ask the user for a new baseline"
        ),
    )
}

fn changed_while_recording(unit: &DiscoveredUnit) -> ApiError {
    refusal(
        &unit.id,
        "the original changed while it was recorded; nothing was recorded",
    )
}

/// A refusal an agent may read: it names units, inputs and proposals from the request or the
/// public history only.
fn refusal(unit: &str, reason: impl AsRef<str>) -> ApiError {
    error(
        ErrorCode::InvalidRequest,
        format!("unit {unit:?}: {}", reason.as_ref()),
    )
}
