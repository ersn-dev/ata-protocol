//! Session-log fold: replays history into the per-unit trusted state (records, contracts,
//! policies, gates, proposals, reveals) the kernel decides from.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ErrorCode, ToolOrigin, ToolProvenance};
use ata_types::decisions::{AcceptedBy, DecisionMode};
use ata_types::json::{serde_json::Value as Json, serde_json::json};
use ata_types::state::{Action, Event, GateEvent, History, Proposal, ReproduceEvent, Session};

use crate::{error, invalid};

pub(super) struct ProposalState {
    proposal: Proposal,
    seq: u64,
    trusted: bool,
    decided: Option<(bool, u64)>,
    /// Who approved it, and when.
    approval: Option<(AcceptedBy, String)>,
    consumed: bool,
    unauthenticated: bool,
}

/// An approved proposal of the trusted history.
pub(super) struct Accepted<'a> {
    pub(super) proposal: &'a Proposal,
    pub(super) by: AcceptedBy,
    pub(super) at: &'a str,
}

/// A unit's active trusted baseline as the signed log describes it, without reading a set.
#[derive(Default)]
pub(super) struct Lineage {
    /// Sequence and digest of the active publication.
    pub(super) seq: u64,
    pub(super) digest: String,
    /// The publication that additions and removals started from; the active one without any.
    pub(super) root: u64,
    pub(super) root_digest: String,
    /// The inputs of a root that itself added a unit's first inputs.
    first_inputs: Option<Vec<String>>,
    /// Inputs at the root that a removal took out since.
    dropped: BTreeSet<String>,
    /// Inputs added since the root and still there, in recording order.
    appended: Vec<String>,
    /// Every scenario that a trusted addition to the unit recorded as new, under any root.
    pub(super) added: BTreeSet<String>,
    /// Every scenario an approved removal took out and nobody added again, under any root.
    pub(super) removed: BTreeSet<String>,
}

/// What one publication does to the unit's baseline.
enum Change {
    /// First recording from the pool.
    Record,
    /// An approved replacement, with the inputs whose approved removal it overtook.
    Replace(Vec<String>),
    /// The first inputs of a unit, added by request.
    FirstInputs(Vec<String>),
    /// New inputs after the active ones.
    Add(Vec<String>),
    /// The active inputs without these.
    Remove(Vec<String>),
}

impl Lineage {
    fn publish(&mut self, seq: u64, digest: &str, change: Change) {
        self.seq = seq;
        digest.clone_into(&mut self.digest);
        if matches!(
            change,
            Change::Record | Change::Replace(_) | Change::FirstInputs(_)
        ) {
            self.root = seq;
            digest.clone_into(&mut self.root_digest);
            self.first_inputs = None;
            self.dropped.clear();
            self.appended.clear();
        }
        match change {
            Change::Record => {}
            Change::Replace(overtaken) => self.removed.extend(overtaken),
            Change::FirstInputs(ids) => {
                self.added.extend(ids.iter().cloned());
                self.first_inputs = Some(ids);
            }
            Change::Add(ids) => {
                for id in &ids {
                    self.removed.remove(id);
                }
                self.added.extend(ids.iter().cloned());
                self.appended.extend(ids);
            }
            Change::Remove(ids) => {
                for id in &ids {
                    match self.appended.iter().position(|appended| appended == id) {
                        Some(index) => drop(self.appended.remove(index)),
                        None => drop(self.dropped.insert(id.clone())),
                    }
                }
                self.removed.extend(ids);
            }
        }
    }

    /// The active inputs in recording order, given those at the root; `None` when the log
    /// does not fit that root.
    pub(super) fn inputs<'a>(&'a self, root: &[&'a str]) -> Option<Vec<&'a str>> {
        if self
            .first_inputs
            .as_ref()
            .is_some_and(|ids| !ids.iter().map(String::as_str).eq(root.iter().copied()))
        {
            return None;
        }
        let mut inputs: Vec<&str> = root
            .iter()
            .copied()
            .filter(|id| !self.dropped.contains(*id))
            .collect();
        if inputs.len() + self.dropped.len() != root.len() {
            return None;
        }
        inputs.extend(self.appended());
        Some(inputs)
    }

    /// The active inputs as far as the log alone names them, and whether these are all. The
    /// log names those at the root only when they were added by request.
    pub(super) fn logged_inputs(&self) -> (Vec<&str>, bool) {
        let root = self.first_inputs.as_ref().and_then(|ids| {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            self.inputs(&ids)
        });
        match root {
            Some(inputs) => (inputs, true),
            None => (self.appended().collect(), false),
        }
    }

    /// Inputs added since the root and still there, in recording order.
    fn appended(&self) -> impl Iterator<Item = &str> {
        self.appended.iter().map(String::as_str)
    }
}

/// A sealed batch that a trusted gate revealed.
pub(super) struct Revealed {
    seq: u64,
    /// Root of the baseline active at that gate.
    pub(super) root: u64,
    /// The baseline active at that gate.
    pub(super) baseline_digest: String,
    /// Address of the revealed batch.
    pub(super) digest: String,
}

/// Authority derived from the log: trusted records, approvals, active contracts, gates.
pub(super) struct Ledger {
    proposals: Vec<ProposalState>,
    /// Active trusted baseline per unit.
    baselines: BTreeMap<String, Lineage>,
    /// Latest baseline digest per unit anywhere in the log, trusted or not; diagnostic only.
    historical_records: BTreeMap<String, String>,
    /// Active approved contract per unit: (digest, approval seq).
    contracts: BTreeMap<String, (String, u64)>,
    /// Latest historical approval per unit; diagnostic only.
    historical_contracts: BTreeMap<String, String>,
    /// Active approved gate policy per unit: (digest, approval seq).
    policies: BTreeMap<String, (String, u64)>,
    /// Latest historical gate policy approval per unit; diagnostic only.
    historical_policies: BTreeMap<String, String>,
    /// Latest trusted gate per unit.
    gates: BTreeMap<String, (u64, GateEvent)>,
    /// Total trusted gate runs per unit in the trusted suffix.
    gate_runs: BTreeMap<String, u64>,
    /// Total trusted forced (`--again`) gate runs per unit in the trusted suffix.
    forced_gate_runs: BTreeMap<String, u64>,
    /// Timestamps of refused `--again` attempts per unit in the trusted suffix.
    rerun_refused: BTreeMap<String, Vec<String>>,
    /// Root of the baseline active at the latest trusted gate per unit.
    gate_roots: BTreeMap<String, u64>,
    /// Initial trusted tool snapshot digest, if snapshotted.
    initial_snapshot: Option<String>,
    /// Active trusted tool snapshot digest, if snapshotted.
    current_snapshot: Option<String>,
    /// Sequence number of the latest tool snapshot event, if snapshotted.
    current_snapshot_seq: Option<u64>,
    /// Total chained snapshot replacements since `init`.
    snapshot_replacements: u64,
    /// Trusted revealed batches per unit in log order.
    revealed: BTreeMap<String, Vec<Revealed>>,
    /// Latest trusted reproduce event per unit.
    pub(super) reproduce: BTreeMap<String, ReproduceEvent>,
    /// Sequence number of the latest trusted reproduce event per unit.
    reproduce_seq: BTreeMap<String, u64>,
}

impl Ledger {
    pub(super) fn read(history: &History) -> Result<Self, ApiError> {
        let recovered = history.recovery.is_some();
        let mut ledger = Self {
            proposals: Vec::new(),
            baselines: BTreeMap::new(),
            historical_records: BTreeMap::new(),
            contracts: BTreeMap::new(),
            historical_contracts: BTreeMap::new(),
            policies: BTreeMap::new(),
            historical_policies: BTreeMap::new(),
            gates: BTreeMap::new(),
            gate_runs: BTreeMap::new(),
            forced_gate_runs: BTreeMap::new(),
            rerun_refused: BTreeMap::new(),
            gate_roots: BTreeMap::new(),
            initial_snapshot: None,
            current_snapshot: None,
            current_snapshot_seq: None,
            snapshot_replacements: 0,
            revealed: BTreeMap::new(),
            reproduce: BTreeMap::new(),
            reproduce_seq: BTreeMap::new(),
        };
        let mut index = BTreeMap::new();
        let mut historical_active = BTreeMap::new();
        let mut historical_active_policy = BTreeMap::new();
        for line in &history.events {
            let trusted = history.trusts(line.seq);
            match &line.event {
                Event::Propose(proposal) => {
                    if index
                        .insert(proposal.id.clone(), ledger.proposals.len())
                        .is_some()
                    {
                        return Err(invalid(format!("duplicate proposal {:?}", proposal.id)));
                    }
                    ledger.proposals.push(ProposalState {
                        proposal: proposal.clone(),
                        seq: line.seq,
                        trusted,
                        decided: None,
                        approval: None,
                        consumed: false,
                        unauthenticated: false,
                    });
                }
                Event::Approve(decision) | Event::Reject(decision) => {
                    let approve = matches!(line.event, Event::Approve(_));
                    let Some(&idx) = index.get(&decision.proposal) else {
                        if trusted {
                            return Err(invalid("decision names an unknown proposal"));
                        }
                        continue;
                    };
                    let entry = &mut ledger.proposals[idx];
                    if !trusted {
                        let proposal = &entry.proposal;
                        if approve
                            && !entry.unauthenticated
                            && proposal.action == Action::SetContract
                            && decision.proposal_digest == proposal.digest()
                            && historical_active.get(&proposal.unit)
                                == proposal
                                    .prior_contract_digest
                                    .as_ref()
                                    .and_then(Option::as_ref)
                        {
                            let digest = staged_object(proposal).to_owned();
                            historical_active.insert(proposal.unit.clone(), digest.clone());
                            ledger
                                .historical_contracts
                                .insert(proposal.unit.clone(), digest);
                        } else if approve
                            && !entry.unauthenticated
                            && proposal.action == Action::SetPolicy
                            && decision.proposal_digest == proposal.digest()
                            && historical_active_policy.get(&proposal.unit)
                                == proposal
                                    .prior_policy_digest
                                    .as_ref()
                                    .and_then(Option::as_ref)
                        {
                            let digest = staged_object(proposal).to_owned();
                            historical_active_policy.insert(proposal.unit.clone(), digest.clone());
                            ledger
                                .historical_policies
                                .insert(proposal.unit.clone(), digest);
                        }
                        entry.unauthenticated = true;
                        continue;
                    }
                    if !entry.trusted
                        || decision.proposal_digest != entry.proposal.digest()
                        || entry.decided.is_some()
                    {
                        return Err(invalid(
                            "decision does not bind an undecided authenticated proposal",
                        ));
                    }
                    entry.decided = Some((approve, line.seq));
                    if approve {
                        entry.approval = Some((decision.mode.into(), decision.at.clone()));
                    }
                    if approve && entry.proposal.action == Action::SetContract {
                        let unit = &entry.proposal.unit;
                        let prior = ledger.contracts.get(unit).map(|(d, _)| d.clone());
                        // Only a current approval activates the exact candidate.
                        if prior == entry.proposal.prior_contract_digest.clone().flatten() {
                            ledger.contracts.insert(
                                unit.clone(),
                                (staged_object(&entry.proposal).to_owned(), line.seq),
                            );
                        }
                    } else if approve && entry.proposal.action == Action::SetPolicy {
                        let unit = &entry.proposal.unit;
                        let prior = ledger.policies.get(unit).map(|(d, _)| d.clone());
                        // Only a current approval activates the exact candidate.
                        if prior == entry.proposal.prior_policy_digest.clone().flatten() {
                            ledger.policies.insert(
                                unit.clone(),
                                (staged_object(&entry.proposal).to_owned(), line.seq),
                            );
                        }
                    }
                }
                Event::Record(event) => {
                    for entry in &event.baselines {
                        ledger
                            .historical_records
                            .insert(entry.unit.clone(), entry.baseline_digest.clone());
                        if !trusted {
                            continue;
                        }
                        let active = ledger.baselines.get(&entry.unit);
                        let new = || entry.added.clone().unwrap_or_default();
                        let change = match (&entry.approval, &entry.extends) {
                            (Some(id), _) => {
                                let approved = index
                                    .get(id)
                                    .and_then(|&idx| ledger.proposals.get_mut(idx))
                                    .filter(|p| p.awaits_publication(&entry.unit, active))
                                    .ok_or_else(|| {
                                        invalid("invalid or reused baseline approval")
                                    })?;
                                approved.consumed = true;
                                let is_candidate = approved.proposal.candidate_digest.as_ref()
                                    == Some(&entry.baseline_digest);
                                match &approved.proposal.scenario_ids {
                                    Some(ids) if entry.extends.is_none() => {
                                        Change::Remove(ids.clone())
                                    }
                                    None if is_candidate
                                        && entry.extends.is_some()
                                        && active.is_none() =>
                                    {
                                        Change::FirstInputs(new())
                                    }
                                    None if is_candidate && entry.extends.is_none() => {
                                        // An approved removal that was interrupted, and then
                                        // overtaken because the baseline was lost, still holds.
                                        let overtaken = ledger
                                            .proposals
                                            .iter()
                                            .filter(|p| {
                                                p.proposal.action == Action::RemoveInputs
                                                    && p.awaits_publication(&entry.unit, active)
                                            })
                                            .flat_map(|p| p.proposal.scenario_ids.iter().flatten())
                                            .cloned()
                                            .collect();
                                        Change::Replace(overtaken)
                                    }
                                    _ => {
                                        return Err(invalid(
                                            "baseline publication is not the approved candidate",
                                        ));
                                    }
                                }
                            }
                            (None, Some(Some(extended))) => {
                                if active.is_none_or(|active| active.digest != *extended) {
                                    return Err(invalid(
                                        "an addition must extend the active trusted baseline",
                                    ));
                                }
                                Change::Add(new())
                            }
                            (None, _) if active.is_some() || recovered => {
                                return Err(invalid(
                                    "baseline publication lacks the required approval",
                                ));
                            }
                            (None, Some(None)) => Change::FirstInputs(new()),
                            (None, None) => Change::Record,
                        };
                        ledger
                            .baselines
                            .entry(entry.unit.clone())
                            .or_default()
                            .publish(line.seq, &entry.baseline_digest, change);
                    }
                }
                Event::Gate(gate) if trusted => {
                    if let Some(digest) = &gate.revealed_digest {
                        let active = ledger
                            .active(&gate.unit)
                            .filter(|active| gate.baseline_digest.as_ref() == Some(&active.digest))
                            .ok_or_else(|| {
                                invalid(
                                    "a gate revealed a batch for a baseline that was not active",
                                )
                            })?;
                        let revealed = Revealed {
                            seq: line.seq,
                            root: active.root,
                            baseline_digest: active.digest.clone(),
                            digest: digest.clone(),
                        };
                        ledger
                            .revealed
                            .entry(gate.unit.clone())
                            .or_default()
                            .push(revealed);
                    }
                    if let Some(root) = ledger.active(&gate.unit).map(|active| active.root) {
                        ledger.gate_roots.insert(gate.unit.clone(), root);
                    }
                    *ledger.gate_runs.entry(gate.unit.clone()).or_default() += 1;
                    if gate.forced {
                        *ledger
                            .forced_gate_runs
                            .entry(gate.unit.clone())
                            .or_default() += 1;
                    }
                    ledger
                        .gates
                        .insert(gate.unit.clone(), (line.seq, gate.clone()));
                }
                Event::RerunRefused(event) if trusted => {
                    ledger
                        .rerun_refused
                        .entry(event.unit.clone())
                        .or_default()
                        .push(event.at.clone());
                }
                Event::Reproduce(reproduce) if trusted => {
                    ledger
                        .reproduce
                        .insert(reproduce.unit.clone(), reproduce.clone());
                    ledger
                        .reproduce_seq
                        .insert(reproduce.unit.clone(), line.seq);
                }
                Event::Snapshot(snapshot) => match (&ledger.current_snapshot, &snapshot.replaces) {
                    (None, None) => {
                        ledger.initial_snapshot = Some(snapshot.snapshot_digest.clone());
                        ledger.current_snapshot = Some(snapshot.snapshot_digest.clone());
                        ledger.current_snapshot_seq = Some(line.seq);
                    }
                    (Some(current), Some(replaces)) if current == replaces => {
                        // After a recovery the user can pin the copy from before it again.
                        let is_pinned_again = *current == snapshot.snapshot_digest
                            && trusted
                            && ledger
                                .current_snapshot_seq
                                .is_some_and(|seq| !history.trusts(seq));
                        ledger.snapshot_replacements += u64::from(!is_pinned_again);
                        ledger.current_snapshot = Some(snapshot.snapshot_digest.clone());
                        ledger.current_snapshot_seq = Some(line.seq);
                    }
                    _ if trusted => {
                        return Err(invalid(
                            "snapshot event does not chain from the current snapshot",
                        ));
                    }
                    _ => {}
                },
                Event::Recover(_) => {
                    historical_active.clear();
                    historical_active_policy.clear();
                    ledger.gate_runs.clear();
                    ledger.forced_gate_runs.clear();
                    ledger.rerun_refused.clear();
                    ledger.reproduce.clear();
                    ledger.reproduce_seq.clear();
                }
                _ => {}
            }
        }
        Ok(ledger)
    }

    /// The unit's active trusted baseline.
    pub(super) fn active(&self, unit: &str) -> Option<&Lineage> {
        self.baselines.get(unit)
    }

    /// Root of the baseline that was active at the unit's latest trusted gate.
    pub(super) fn gate_root(&self, unit: &str) -> Option<u64> {
        self.gate_roots.get(unit).copied()
    }

    /// The latest baseline digest of a unit whose only baselines are unauthenticated.
    pub(super) fn untrusted_record(&self, unit: &str) -> Option<&str> {
        self.historical_records
            .get(unit)
            .filter(|_| self.active(unit).is_none())
            .map(String::as_str)
    }

    pub(super) fn contract(&self, unit: &str) -> Option<(&String, &u64)> {
        self.contracts.get(unit).map(|(d, s)| (d, s))
    }

    pub(super) fn untrusted_contract(&self, unit: &str) -> Option<&str> {
        self.historical_contracts.get(unit).map(String::as_str)
    }

    pub(super) fn policy(&self, unit: &str) -> Option<(&String, &u64)> {
        self.policies.get(unit).map(|(d, s)| (d, s))
    }

    pub(super) fn untrusted_policy(&self, unit: &str) -> Option<&str> {
        self.historical_policies.get(unit).map(String::as_str)
    }

    pub(super) fn contract_state(&self, unit: &str) -> Json {
        if let Some((digest, _)) = self.contract(unit) {
            json!({"state": "approved", "digest": digest})
        } else if let Some(digest) = self.untrusted_contract(unit) {
            json!({"state": "unauthenticated", "digest": digest})
        } else {
            json!({"state": "none"})
        }
    }

    pub(super) fn gate(&self, unit: &str) -> Option<(u64, &GateEvent)> {
        self.gates.get(unit).map(|(seq, gate)| (*seq, gate))
    }

    pub(super) fn gate_runs(&self, unit: &str) -> u64 {
        self.gate_runs.get(unit).copied().unwrap_or(0)
    }

    pub(super) fn forced_gate_runs(&self, unit: &str) -> u64 {
        self.forced_gate_runs.get(unit).copied().unwrap_or(0)
    }

    pub(super) fn rerun_refused(&self, unit: &str) -> &[String] {
        self.rerun_refused.get(unit).map_or(&[], Vec::as_slice)
    }

    pub(super) fn reproduce_seq(&self, unit: &str) -> Option<u64> {
        self.reproduce_seq.get(unit).copied()
    }

    pub(super) fn current_snapshot(&self) -> Option<&str> {
        self.current_snapshot.as_deref()
    }

    pub(super) fn current_snapshot_seq(&self) -> Option<u64> {
        self.current_snapshot_seq
    }

    pub(super) fn snapshot_replacements(&self) -> u64 {
        self.snapshot_replacements
    }

    pub(super) fn tool_provenance(&self, session: &Session) -> ToolProvenance {
        let (origin, reference) = match (&session.manifest_name, &session.manifest) {
            (Some(name), None) => (ToolOrigin::Installed, name.clone()),
            (None, Some(manifest)) => (ToolOrigin::Manifest, manifest.clone()),
            _ => unreachable!("validated session specifies manifest_name or manifest"),
        };
        let snapshotted = session.is_snapshotted();
        ToolProvenance {
            origin,
            reference,
            snapshotted,
            snapshot_digest: if snapshotted {
                self.current_snapshot.clone()
            } else {
                None
            },
            snapshot_replaced: self.snapshot_replacements > 0,
            replacement_count: self.snapshot_replacements,
        }
    }

    /// Trusted revealed batches of `unit` under every root, in log order.
    pub(super) fn revealed(&self, unit: &str) -> &[Revealed] {
        self.revealed.get(unit).map_or(&[], Vec::as_slice)
    }

    /// Latest trusted reproduce event and its log sequence for `unit`.
    pub(super) fn reproduce_event(&self, unit: &str) -> Option<(u64, &ReproduceEvent)> {
        self.reproduce
            .get(unit)
            .map(|event| (self.reproduce_seq[unit], event))
    }

    /// Whether a trusted gate after `seq` revealed a batch under `root`.
    pub(super) fn has_revealed_after(&self, unit: &str, root: u64, seq: u64) -> bool {
        self.revealed(unit)
            .iter()
            .any(|revealed| revealed.root == root && revealed.seq > seq)
    }

    /// Undecided current proposals, in log order. No work waits for one.
    pub(super) fn undecided(&self) -> impl Iterator<Item = &Proposal> {
        self.proposals
            .iter()
            .filter(|entry| {
                entry.trusted
                    && entry.decided.is_none()
                    && self.proposal_is_current(&entry.proposal)
            })
            .map(|entry| &entry.proposal)
    }

    /// Every approved proposal of `unit`, in the order of the approvals.
    pub(super) fn accepted(&self, unit: &str) -> Vec<Accepted<'_>> {
        let mut approved: Vec<_> = self
            .proposals
            .iter()
            .filter(|entry| entry.proposal.unit == unit)
            .filter_map(|entry| Some((entry.decided?.1, entry, entry.approval.as_ref()?)))
            .collect();
        approved.sort_unstable_by_key(|(seq, ..)| *seq);
        approved
            .into_iter()
            .map(|(_, entry, (by, at))| Accepted {
                proposal: &entry.proposal,
                by: *by,
                at,
            })
            .collect()
    }

    /// The proposal of `unit` that the user rejected last. After it no mode accepts anything
    /// for the unit (state-and-trust §6.4).
    pub(super) fn last_rejected(&self, unit: &str) -> Option<&str> {
        self.proposals
            .iter()
            .filter(|entry| entry.proposal.unit == unit)
            .filter_map(|entry| match entry.decided {
                Some((false, seq)) => Some((seq, entry.proposal.id.as_str())),
                _ => None,
            })
            .max()
            .map(|(_, id)| id)
    }

    /// Whether `mode` may accept `proposal` in place of the user.
    pub(super) fn accepts(&self, mode: DecisionMode, proposal: &Proposal) -> bool {
        mode.covers(proposal.action) && self.last_rejected(&proposal.unit).is_none()
    }

    /// Whether a later proposal that is approved or among `candidates` asks for the same kind
    /// of change of the same state. Removals never compete.
    pub(super) fn is_superseded(&self, proposal: &Proposal, candidates: &[&Proposal]) -> bool {
        let same_state = |other: &Proposal| {
            other.unit == proposal.unit
                && other.action == proposal.action
                && other.prior_contract_digest == proposal.prior_contract_digest
                && other.prior_policy_digest == proposal.prior_policy_digest
                && other.replaces == proposal.replaces
        };
        proposal.action != Action::RemoveInputs
            && self
                .proposals
                .iter()
                .skip_while(|entry| entry.proposal.id != proposal.id)
                .skip(1)
                .any(|entry| {
                    same_state(&entry.proposal)
                        && match entry.decided {
                            Some((approved, _)) => approved,
                            None => candidates.iter().any(|p| p.id == entry.proposal.id),
                        }
                })
    }

    /// Trusted `set-contract` proposals for `unit` that the user rejected.
    pub(super) fn rejected_contracts(&self, unit: &str) -> impl Iterator<Item = &Proposal> {
        self.proposals
            .iter()
            .filter(move |entry| {
                entry.trusted
                    && matches!(entry.decided, Some((false, _)))
                    && entry.proposal.unit == unit
                    && entry.proposal.action == Action::SetContract
            })
            .map(|entry| &entry.proposal)
    }

    /// Whether the log still holds the state `proposal` was made for. For a removal,
    /// `Context::proposal_is_current` also checks the active set.
    pub(super) fn proposal_is_current(&self, proposal: &Proposal) -> bool {
        match proposal.action {
            Action::SetContract => {
                self.contract(&proposal.unit)
                    .map(|(digest, _)| digest.as_str())
                    == proposal
                        .prior_contract_digest
                        .as_ref()
                        .and_then(Option::as_deref)
            }
            Action::SetPolicy => {
                self.policy(&proposal.unit)
                    .map(|(digest, _)| digest.as_str())
                    == proposal
                        .prior_policy_digest
                        .as_ref()
                        .and_then(Option::as_deref)
            }
            Action::ReRecord | Action::RemoveInputs => {
                binds_publication(proposal, self.active(&proposal.unit))
            }
        }
    }

    pub(super) fn unauthenticated(&self, unit: &str) -> Vec<String> {
        self.proposals
            .iter()
            .filter(|p| p.proposal.unit == unit && (p.unauthenticated || !p.trusted))
            .map(|p| p.proposal.id.clone())
            .collect()
    }

    /// Approved proposals for the active baseline that no publication has consumed yet.
    pub(super) fn approved(&self, unit: &str, action: Action) -> impl Iterator<Item = &Proposal> {
        self.proposals
            .iter()
            .filter(move |p| {
                p.proposal.action == action && p.awaits_publication(unit, self.active(unit))
            })
            .map(|p| &p.proposal)
    }

    /// The undecided proposal to replace the active baseline with `candidate`.
    pub(super) fn pending_rerecord(&self, unit: &str, candidate: &str) -> Option<&Proposal> {
        self.proposals
            .iter()
            .find(|p| {
                p.trusted
                    && p.decided.is_none()
                    && p.proposal.action == Action::ReRecord
                    && p.proposal.unit == unit
                    && binds_publication(&p.proposal, self.active(unit))
                    && p.proposal.candidate_digest.as_deref() == Some(candidate)
            })
            .map(|p| &p.proposal)
    }

    pub(super) fn proposal(&self, id: &str) -> Result<&ProposalState, ApiError> {
        self.proposals
            .iter()
            .find(|p| p.proposal.id == id)
            .ok_or_else(|| {
                error(
                    ErrorCode::UnknownProposal,
                    format!("unknown proposal {id:?}"),
                )
            })
    }

    pub(super) fn next_id(&self) -> String {
        let existing: BTreeSet<_> = self
            .proposals
            .iter()
            .map(|p| p.proposal.id.as_str())
            .collect();
        (self.proposals.len() + 1..)
            .map(|n| format!("p-{n}"))
            .find(|id| !existing.contains(id.as_str()))
            .expect("finite log cannot exhaust proposal ids")
    }
}

impl ProposalState {
    pub(super) fn proposal(&self) -> &Proposal {
        &self.proposal
    }

    pub(super) fn seq(&self) -> u64 {
        self.seq
    }

    /// Sequence of the decision, if there is one.
    pub(super) fn decided_at(&self) -> Option<u64> {
        self.decided.map(|(_, seq)| seq)
    }

    /// Whether an approval allows one more publication over `active`.
    fn awaits_publication(&self, unit: &str, active: Option<&Lineage>) -> bool {
        self.trusted
            && matches!(self.decided, Some((true, _)))
            && !self.consumed
            && self.proposal.unit == unit
            && binds_publication(&self.proposal, active)
            // A proposal can only name a publication that came before it.
            && (self.proposal.replaces.flatten())
                .or(self.proposal.root)
                .is_none_or(|named| self.seq > named)
    }
}

/// Whether a baseline proposal was made for `active`: a replacement for exactly that
/// publication, a removal for any publication with the same root.
fn binds_publication(proposal: &Proposal, active: Option<&Lineage>) -> bool {
    match proposal.action {
        Action::ReRecord => proposal.replaces == Some(active.map(|active| active.seq)),
        Action::RemoveInputs => active.is_some_and(|active| proposal.root == Some(active.root)),
        Action::SetContract | Action::SetPolicy => false,
    }
}

/// The object a contract, policy or replacement proposal stages.
pub(super) fn staged_object(proposal: &Proposal) -> &str {
    proposal
        .artifact()
        .expect("only a removal stages no object")
}
