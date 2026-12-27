//! Per-call store view: one locked transaction with the session, history and ledger, plus
//! typed object reads and the trusted/effective state lookups built on them.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ErrorCode, StatusRequest};
use ata_types::baseline::BaselineSet;
use ata_types::compare::ComparisonSource;
use ata_types::contract::{CompareSettings, Contract, Rule};
use ata_types::json::{canonical_json, digest, parse_strict, validate_plain};
use ata_types::policy::{DefaultsSource, GatePolicy};
use ata_types::scenario::Scenario;
use ata_types::sealed::{RevealedBatch, SealedEntry, SealedStore};
use ata_types::sides::{DiscoveredUnit, MadeFrom};
use ata_types::state::{Action, Event, GateEvent, History, Proposal, Session, StoreTransaction};

use crate::gate::{original_observations, validate_replay_records};
use crate::ledger::{Ledger, Revealed, staged_object};
use crate::plan::without;
use crate::{error, invalid, unauthenticated_history, unknown};

pub(super) struct Context {
    pub(super) tx: Box<dyn StoreTransaction>,
    pub(super) session: Session,
    pub(super) history: History,
    pub(super) ledger: Ledger,
}

/// A unit's active trusted baseline and everything bound to its root (state-and-trust §5.3).
pub(super) struct Baseline {
    /// Sequence of the active publication.
    pub(super) seq: u64,
    pub(super) digest: String,
    /// Sequence and digest of the publication that additions and removals started from.
    pub(super) root: u64,
    root_digest: String,
    /// `B0`: the active set, added inputs included.
    pub(super) set: BaselineSet,
    /// Inputs that gates revealed under this root, in log order.
    pub(super) revealed: Vec<SealedEntry>,
    /// Scenarios the hidden partition is drawn from, sorted (verification §6.2).
    pub(super) eligible: Vec<String>,
    /// Scenarios of `set` and `revealed`.
    known: BTreeSet<String>,
    /// Scenarios of `set` that its root does not hold.
    later: BTreeSet<String>,
    /// Scenarios that gates revealed under any root.
    revealed_ids: BTreeSet<String>,
    /// Every scenario that a trusted addition to the unit recorded as new.
    added: BTreeSet<String>,
    /// Scenarios taken out by an approved removal and not added again.
    removed: BTreeSet<String>,
    /// Whether a batch revealed under an earlier root cannot be read. An input that a gate
    /// already showed could then pass for an unseen one.
    pub(super) earlier_batch_lost: bool,
}

/// What can still be read of an active baseline that is missing or damaged in part.
pub(super) struct Remains {
    pub(super) seq: u64,
    pub(super) digest: String,
    /// The active set, if it is not the damaged part.
    pub(super) set: Option<BaselineSet>,
    /// The set at the root, if the active set is lost and this one is not.
    pub(super) root_set: Option<BaselineSet>,
    /// The inputs of the active set, as far as the log and a readable set name them.
    pub(super) inputs: Vec<String>,
    /// Whether `inputs` names all of them.
    pub(super) inputs_complete: bool,
    /// Inputs revealed under the active root, from the batches that can be read.
    pub(super) revealed: Vec<SealedEntry>,
    /// How many batches under the active root cannot be read.
    pub(super) lost_batches: usize,
}

/// What the undecided contract proposals of a unit declare new requirements.
#[derive(Default)]
pub(super) struct Requirements {
    /// The proposal that lists each scenario.
    pub(super) proposals: BTreeMap<String, String>,
    /// A proposal whose document is lost, so any new input may be a requirement of it.
    unreadable: Option<String>,
}

impl Requirements {
    /// Why an input that no readable proposal lists may still be a requirement, and what to do.
    pub(super) fn unknown(&self) -> Option<String> {
        self.unreadable.as_ref().map(|proposal| {
            format!(
                "the stored document of contract proposal {proposal}, which nobody has decided, is missing or damaged, and it may declare a new input a new requirement; restore the document in `.ata/objects/`, or let the user reject the proposal, and then record the unit"
            )
        })
    }
}

impl Baseline {
    /// The effective visible baseline: `B0` with the revealed inputs.
    pub(super) fn effective(&self) -> BaselineSet {
        merge_baseline(&self.set, &self.revealed)
    }

    /// Whether the scenario is already recorded or revealed.
    pub(super) fn knows(&self, scenario_id: &str) -> bool {
        self.known.contains(scenario_id)
    }

    /// Whether the user removed the scenario and nobody added it again.
    pub(super) fn removed(&self, scenario_id: &str) -> bool {
        self.removed.contains(scenario_id)
    }

    /// The inputs of `set` that a sealed batch of this origin is made from.
    pub(super) fn inputs(&self, made_from: MadeFrom) -> Vec<Scenario> {
        let added = made_from == MadeFrom::Added;
        let scenarios = self.set.scenarios.iter();
        scenarios
            .filter(|scenario| self.later.contains(&scenario.scenario_id) == added)
            .cloned()
            .collect()
    }

    /// Every scenario that no new sealed input may repeat: it is stored already, or it was seen.
    pub(super) fn sealed_known_ids(
        &self,
        store: &SealedStore,
        contract: &Contract,
    ) -> BTreeSet<String> {
        [&self.known, &self.revealed_ids, &self.added, &self.removed]
            .into_iter()
            .flatten()
            .chain(store.entries().map(|entry| &entry.scenario.scenario_id))
            .chain(contract.scenarios.iter().map(|s| &s.scenario_id))
            .cloned()
            .collect()
    }

    /// Private storage key of the sealed batches. Recovery from a rolled-back log can use a
    /// sequence again, so the root's digest is part of the key.
    fn sealed_store_key(&self) -> String {
        let hash = digest(format!(
            "{}\0{}\0{}",
            self.set.unit, self.root, self.root_digest
        ));
        format!("sealed-batches-{}", &hash[7..])
    }

    /// Key and content of the private store without any batch.
    pub(super) fn emptied_store(&self) -> (String, String) {
        let empty = SealedStore::empty(self.set.unit.clone(), self.root);
        (self.sealed_store_key(), empty.to_canonical())
    }
}

impl Context {
    /// Read the history again after this call committed an event.
    pub(super) fn refresh(&mut self) -> Result<(), ApiError> {
        self.history = self.tx.history()?;
        self.ledger = Ledger::read(&self.history)?;
        Ok(())
    }

    /// Show the state as it was before the log line `seq`, for the review of a decided proposal.
    pub(super) fn rewind(&mut self, seq: u64) -> Result<(), ApiError> {
        self.history.events.retain(|line| line.seq < seq);
        self.ledger = Ledger::read(&self.history)?;
        Ok(())
    }

    /// Inputs that the unauthenticated history removed from `unit`; diagnostic only.
    pub(super) fn untrusted_removals(&self, unit: &str) -> BTreeSet<&String> {
        let untrusted = || {
            let events = self.history.events.iter();
            events
                .filter(|line| !self.history.trusts(line.seq))
                .map(|line| &line.event)
        };
        let approved: BTreeSet<&str> = untrusted()
            .filter_map(|event| match event {
                Event::Approve(decision) => Some(decision.proposal.as_str()),
                _ => None,
            })
            .collect();
        untrusted()
            .filter_map(|event| match event {
                Event::Propose(p) if p.unit == unit && approved.contains(p.id.as_str()) => {
                    p.scenario_ids.as_ref()
                }
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// Whether the unit's only recording is in history that is still untrusted. After a recovery
    /// this is over: the unit is then one without a baseline, whose first one needs approval.
    pub(super) fn awaits_recovery(&self, unit: &str) -> bool {
        self.history.trusted_from.is_none() && self.ledger.untrusted_record(unit).is_some()
    }

    pub(super) fn require_trusted(&self) -> Result<(), ApiError> {
        self.history
            .trusted_from
            .map(|_| ())
            .ok_or_else(unauthenticated_history)
    }

    /// Units of the latest trusted discovery. Read-only callers may fall back to the latest
    /// discovery in unauthenticated history (labelled through status reasons).
    pub(super) fn units(&self, trusted_only: bool) -> Vec<DiscoveredUnit> {
        self.history
            .events
            .iter()
            .rev()
            .find_map(|line| match &line.event {
                Event::Discover(event)
                    if self.history.trusts(line.seq)
                        || (!trusted_only && self.history.trusted_from.is_none()) =>
                {
                    Some(event.units.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    pub(super) fn unit(&self, id: &str) -> Result<DiscoveredUnit, ApiError> {
        self.units(false)
            .into_iter()
            .find(|unit| unit.id == id)
            .ok_or_else(|| unknown(id))
    }

    pub(super) fn status_units(
        &self,
        request: StatusRequest,
    ) -> Result<Vec<DiscoveredUnit>, ApiError> {
        match request.unit {
            Some(id) => Ok(vec![self.unit(&id)?]),
            None => Ok(self.units(false)),
        }
    }

    pub(super) fn object(&self, address: &str) -> Result<String, ApiError> {
        self.tx
            .object(address.to_owned())?
            .ok_or_else(|| invalid(format!("committed object {address} is missing")))
    }

    pub(super) fn baseline_set(&self, address: &str) -> Result<BaselineSet, ApiError> {
        let set: BaselineSet = self
            .object(address)?
            .parse()
            .map_err(|err| invalid(format!("invalid baseline set {address}: {err}")))?;
        Ok(set)
    }

    pub(super) fn contract_object(&self, address: &str) -> Result<Contract, ApiError> {
        let text = self.object(address)?;
        let contract = Contract::parse(&text)
            .map_err(|err| invalid(format!("invalid stored contract {address}: {err}")))?;
        if contract.to_canonical() != text {
            return Err(invalid(format!(
                "stored contract {address} is not canonical"
            )));
        }
        Ok(contract)
    }

    pub(super) fn policy_object(&self, address: &str) -> Result<GatePolicy, ApiError> {
        let text = self.object(address)?;
        let policy = GatePolicy::parse(&text)
            .map_err(|err| invalid(format!("invalid stored policy {address}: {err}")))?;
        if policy.to_canonical() != text {
            return Err(invalid(format!("stored policy {address} is not canonical")));
        }
        Ok(policy)
    }

    pub(super) fn revealed_batch(&self, address: &str) -> Result<RevealedBatch, ApiError> {
        let batch: RevealedBatch = self
            .object(address)?
            .parse()
            .map_err(|err| invalid(format!("invalid revealed batch {address}: {err}")))?;
        Ok(batch)
    }

    /// The entries of one trusted revealed batch of `unit`.
    pub(super) fn revealed_entries(
        &self,
        unit: &str,
        revealed: &Revealed,
    ) -> Result<Vec<SealedEntry>, ApiError> {
        let batch = self.revealed_batch(&revealed.digest)?;
        if batch.unit != unit || batch.baseline_digest != revealed.baseline_digest {
            return Err(invalid(format!(
                "revealed batch {} disagrees with its gate event",
                revealed.digest
            )));
        }
        Ok(batch.entries)
    }

    /// The baseline set of `unit` at `address`.
    fn unit_set(&self, unit: &str, address: &str) -> Result<BaselineSet, ApiError> {
        let set = self.baseline_set(address)?;
        if set.unit != unit {
            return Err(invalid("baseline set unit disagrees with its record event"));
        }
        Ok(set)
    }

    /// The unit's stored sealed batches under the baseline's root. An input that a gate revealed,
    /// somebody added or the contract requires is no longer unseen, so it is left out.
    pub(super) fn sealed_store(
        &self,
        baseline: &Baseline,
        contract: &Contract,
    ) -> Result<SealedStore, ApiError> {
        let unit = &baseline.set.unit;
        let Some(text) = self.tx.get_private(baseline.sealed_store_key())? else {
            return Ok(SealedStore::empty(unit.clone(), baseline.root));
        };
        let mut store: SealedStore = text
            .parse()
            .map_err(|err| invalid(format!("invalid sealed batches: {err}")))?;
        if store.unit != *unit || store.root != baseline.root {
            return Err(invalid("sealed batches binding mismatch"));
        }
        let had_entries = store.entries().next().is_some();
        for batch in &mut store.batches {
            batch.entries.retain(|entry| {
                let id = &entry.scenario.scenario_id;
                !baseline.revealed_ids.contains(id)
                    && !baseline.added.contains(id)
                    && !contract.scenarios.iter().any(|s| s.scenario_id == *id)
            });
        }
        // Batches that a gate ran are gone, even if one of them says that no more inputs exist.
        if had_entries && store.entries().next().is_none() {
            store.batches.clear();
        }
        Ok(store)
    }

    pub(super) fn put_sealed_store(
        &mut self,
        baseline: &Baseline,
        store: &SealedStore,
    ) -> Result<(), ApiError> {
        self.tx
            .put_private(baseline.sealed_store_key(), store.to_canonical())
    }

    /// The unit's active trusted baseline; the only way to trust one. The kernel checked every
    /// addition and removal in full before it signed them, so the active set and its root are
    /// enough here: their inputs must be what the log says, however long the history is.
    pub(super) fn baseline(&self, unit: &str) -> Result<Baseline, ApiError> {
        let Some(active) = self.ledger.active(unit) else {
            if self.awaits_recovery(unit) {
                return Err(unauthenticated_history());
            }
            return Err(error(
                ErrorCode::NotRecorded,
                format!("no trusted baseline for {unit:?}"),
            ));
        };
        let set = self.unit_set(unit, &active.digest)?;
        let root = if active.root == active.seq {
            None
        } else {
            Some(self.unit_set(unit, &active.root_digest)?)
        };
        let root_ids = input_ids(root.as_ref().unwrap_or(&set));
        if active.inputs(&root_ids) != Some(input_ids(&set)) {
            return Err(invalid(format!(
                "baseline set {} does not hold the inputs that its record events name",
                active.digest
            )));
        }
        let mut known: BTreeSet<String> = input_ids(&set).into_iter().map(str::to_owned).collect();
        let mut later = BTreeSet::new();
        if root.is_some() {
            let root_ids: BTreeSet<&str> = root_ids.iter().copied().collect();
            later.extend(
                known
                    .iter()
                    .filter(|id| !root_ids.contains(id.as_str()))
                    .cloned(),
            );
        }
        let mut eligible: BTreeSet<&str> = root_ids
            .into_iter()
            .filter(|id| known.contains(*id) && !active.added.contains(*id))
            .collect();
        let mut revealed = Vec::new();
        let mut revealed_ids = BTreeSet::new();
        let mut earlier_batch_lost = false;
        for batch in self.ledger.revealed(unit) {
            let current = batch.root == active.root;
            let entries = match self.revealed_entries(unit, batch) {
                Ok(entries) => entries,
                Err(err) if !current && err.code == ErrorCode::InvalidStateFile => {
                    earlier_batch_lost = true;
                    continue;
                }
                Err(err) => return Err(err),
            };
            for entry in entries {
                let id = &entry.scenario.scenario_id;
                eligible.remove(id.as_str());
                revealed_ids.insert(id.clone());
                if current && known.insert(id.clone()) {
                    revealed.push(entry);
                }
            }
        }
        if earlier_batch_lost {
            // An eligible scenario could be one that a gate already showed.
            eligible.clear();
        }
        Ok(Baseline {
            seq: active.seq,
            digest: active.digest.clone(),
            root: active.root,
            root_digest: active.root_digest.clone(),
            eligible: eligible.into_iter().map(str::to_owned).collect(),
            set,
            revealed,
            known,
            later,
            revealed_ids,
            added: active.added.clone(),
            removed: active.removed.clone(),
            earlier_batch_lost,
        })
    }

    /// What is left of the unit's active baseline when an object it needs is missing or
    /// damaged; `None` when all of them can be read, or when there is no baseline.
    pub(super) fn damaged_baseline(&self, unit: &str) -> Result<Option<Remains>, ApiError> {
        let Some(active) = self.ledger.active(unit) else {
            return Ok(None);
        };
        let set = readable(self.unit_set(unit, &active.digest))?;
        let root = if active.root == active.seq {
            None
        } else {
            readable(self.unit_set(unit, &active.root_digest))?
        };
        let root_lost = active.root != active.seq && root.is_none();
        let mut revealed = Vec::new();
        let mut lost_batches = 0;
        for batch in self.ledger.revealed(unit) {
            if batch.root == active.root {
                match readable(self.revealed_entries(unit, batch))? {
                    Some(entries) => revealed.extend(entries),
                    None => lost_batches += 1,
                }
            }
        }
        if set.is_some() && !root_lost && lost_batches == 0 {
            return Ok(None);
        }
        let listed = match (&set, &root) {
            (Some(set), _) => Some(input_ids(set)),
            (None, Some(root)) => active.inputs(&input_ids(root)),
            (None, None) => None,
        };
        let (inputs, inputs_complete) =
            listed.map_or_else(|| active.logged_inputs(), |inputs| (inputs, true));
        Ok(Some(Remains {
            seq: active.seq,
            digest: active.digest.clone(),
            inputs: inputs.into_iter().map(str::to_owned).collect(),
            inputs_complete,
            root_set: root.filter(|_| set.is_none()),
            set,
            revealed,
            lost_batches,
        }))
    }

    /// The unit's active trusted baseline, or `None` for a unit that has none.
    pub(super) fn active_baseline(&self, unit: &str) -> Result<Option<Baseline>, ApiError> {
        self.ledger
            .active(unit)
            .map(|_| self.baseline(unit))
            .transpose()
    }

    /// Whether approving `proposal` now would still take effect.
    pub(super) fn proposal_is_current(&self, proposal: &Proposal) -> Result<bool, ApiError> {
        if !self.ledger.proposal_is_current(proposal) {
            return Ok(false);
        }
        match &proposal.scenario_ids {
            Some(ids) => Ok(without(&self.baseline(&proposal.unit)?.set, ids).is_some()),
            None => Ok(true),
        }
    }

    /// The current undecided proposals of `unit`, or of all discovered units, in log order.
    /// One for a unit that the latest discovery lacks waits until the unit is back.
    pub(super) fn waiting(&self, unit: Option<&str>) -> Result<Vec<&Proposal>, ApiError> {
        let units = self.units(true);
        let mut waiting = Vec::new();
        for proposal in self.ledger.undecided() {
            if unit.is_none_or(|unit| proposal.unit == unit)
                && units.iter().any(|unit| unit.id == proposal.unit)
                // Whether a removal still fits cannot be told while the baseline is damaged.
                && readable(self.proposal_is_current(proposal))?.unwrap_or(true)
            {
                waiting.push(proposal);
            }
        }
        Ok(waiting)
    }

    /// Whether the document that `proposal` stages can be read.
    pub(super) fn document_is_readable(&self, proposal: &Proposal) -> Result<bool, ApiError> {
        Ok(match proposal.action {
            Action::RemoveInputs => true,
            Action::ReRecord => readable(self.baseline_set(staged_object(proposal)))?.is_some(),
            Action::SetContract => {
                readable(self.contract_object(staged_object(proposal)))?.is_some()
            }
            Action::SetPolicy => readable(self.policy_object(staged_object(proposal)))?.is_some(),
        })
    }

    /// Whether the documents that say what `proposal` changes can be read: its own, and the
    /// contract or policy that it replaces.
    pub(super) fn changes_are_readable(&self, proposal: &Proposal) -> Result<bool, ApiError> {
        if !self.document_is_readable(proposal)? {
            return Ok(false);
        }
        if let Some(Some(prior)) = &proposal.prior_contract_digest {
            return Ok(readable(self.contract_object(prior))?.is_some());
        }
        if let Some(Some(prior)) = &proposal.prior_policy_digest {
            return Ok(readable(self.policy_object(prior))?.is_some());
        }
        Ok(true)
    }

    /// What undecided contract proposals of `unit` declare new requirements.
    pub(super) fn undecided_requirements(&self, unit: &str) -> Result<Requirements, ApiError> {
        let mut requirements = Requirements::default();
        for proposal in self.ledger.undecided() {
            if proposal.unit == unit && proposal.action == Action::SetContract {
                let Some(contract) = readable(self.contract_object(staged_object(proposal)))?
                else {
                    requirements.unreadable = Some(proposal.id.clone());
                    continue;
                };
                for scenario in contract.scenarios {
                    let id = proposal.id.clone();
                    requirements.proposals.insert(scenario.scenario_id, id);
                }
            }
        }
        Ok(requirements)
    }

    /// Resolve the remaining evidence after status has checked the baseline.
    pub(super) fn gate_evidence(&self, gate: &GateEvent) -> Result<(), String> {
        fn address(address: &Option<String>) -> Result<&str, String> {
            address
                .as_deref()
                .ok_or_else(|| "a passing gate does not address all of its evidence".into())
        }
        let object = |address: &str| {
            self.object(address)
                .map_err(|err| format!("gate evidence {address} cannot be resolved: {err}"))
        };
        if let Some(contract) = &gate.contract_digest {
            self.contract_object(contract)
                .map_err(|err| err.to_string())?;
        }
        if let Some(policy) = &gate.policy_digest {
            self.policy_object(policy).map_err(|err| err.to_string())?;
        }
        if let Some(revealed) = &gate.revealed_digest {
            let batch = self
                .revealed_batch(revealed)
                .map_err(|err| err.to_string())?;
            if batch.unit != gate.unit
                || gate.baseline_digest.as_deref() != Some(batch.baseline_digest.as_str())
            {
                return Err(format!(
                    "revealed batch {revealed} disagrees with its gate event"
                ));
            }
        }
        let plan = object(address(&gate.plan_digest)?)?;
        let json = parse_strict(&plan).map_err(|err| err.to_string())?;
        validate_plain(&json)?;
        if canonical_json(&json)? != plan {
            return Err("gate plan is not canonical".into());
        }
        validate_replay_records(&object(address(&gate.observations_digest)?)?)?;
        let report = gate
            .report_digest
            .as_deref()
            .ok_or("a passing gate does not address its report")?;
        let text = object(report)?;
        let original = original_observations(&text)?;
        if gate.baseline_digest.is_some() {
            let original =
                original.ok_or("a passing gate does not address its original replay records")?;
            validate_replay_records(&object(&original)?)?;
        } else {
            if gate.contract_digest.is_none() {
                return Err("a baseline-free passing gate must bind an approved contract".into());
            }
            if original.is_some() {
                return Err(
                    "a baseline-free passing gate must not address original replay records".into(),
                );
            }
        }
        Ok(())
    }

    pub(super) fn is_baseline_free_eligible(&self, unit: &str) -> bool {
        self.history.trusted_from.is_some()
            && self.history.recovery.is_none()
            && self.ledger.active(unit).is_none()
            && self.ledger.untrusted_record(unit).is_none()
            && self
                .active_contract(unit, None, Vec::new())
                .is_ok_and(|(c, _, _)| c.digest().is_some() && !c.scenarios.is_empty())
    }

    pub(super) fn active_contract(
        &self,
        unit: &str,
        default_compare: Option<CompareSettings>,
        default_may_differ: Vec<Rule>,
    ) -> Result<(Contract, ComparisonSource, DefaultsSource), ApiError> {
        match self.ledger.contract(unit) {
            None => {
                if default_compare.is_some() || !default_may_differ.is_empty() {
                    let comp_source = if default_compare.is_some() {
                        ComparisonSource::Tool
                    } else {
                        ComparisonSource::Default
                    };
                    Ok((
                        Contract::implicit_with_rules(
                            unit,
                            default_compare.unwrap_or_default(),
                            default_may_differ,
                        ),
                        comp_source,
                        DefaultsSource::Tool,
                    ))
                } else {
                    Ok((
                        Contract::implicit(unit),
                        ComparisonSource::Default,
                        DefaultsSource::Default,
                    ))
                }
            }
            Some((address, _)) => {
                let contract = self.contract_object(address)?;
                if contract.unit != unit {
                    return Err(invalid(
                        "approved contract unit disagrees with its proposal",
                    ));
                }
                Ok((
                    contract,
                    ComparisonSource::Contract,
                    DefaultsSource::Approved,
                ))
            }
        }
    }

    pub(super) fn active_policy(&self, unit: &str) -> Result<GatePolicy, ApiError> {
        match self.ledger.policy(unit) {
            None => Ok(GatePolicy::implicit(unit)),
            Some((address, _)) => {
                let policy = self.policy_object(address)?;
                if policy.unit != unit {
                    return Err(invalid("approved policy unit disagrees with its proposal"));
                }
                Ok(policy)
            }
        }
    }
}

/// Scenario ids of a set in recording order.
fn input_ids(set: &BaselineSet) -> Vec<&str> {
    set.scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.as_str())
        .collect()
}

/// `None` for a missing or damaged object; any other failure stays an error.
pub(super) fn readable<T>(object: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match object {
        Ok(object) => Ok(Some(object)),
        Err(err) if err.code == ErrorCode::InvalidStateFile => Ok(None),
        Err(err) => Err(err),
    }
}

/// `B0` followed by the revealed inputs, which it never contains.
fn merge_baseline(b0: &BaselineSet, revealed: &[SealedEntry]) -> BaselineSet {
    let mut effective = b0.clone();
    for entry in revealed {
        effective.scenarios.push(entry.scenario.clone());
        effective
            .observations
            .extend(entry.observations.iter().cloned());
    }
    effective
}
