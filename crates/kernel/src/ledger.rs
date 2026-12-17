//! Session-log fold: replays history into the per-unit trusted state (records, contracts,
//! policies, gates, proposals, reveals) the kernel decides from.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ErrorCode, ToolOrigin, ToolProvenance};
use ata_types::json::{serde_json::Value as Json, serde_json::json};
use ata_types::state::{Action, Event, GateEvent, History, Proposal, ReproduceEvent, Session};

use crate::{error, invalid};

pub(super) struct ProposalState {
    proposal: Proposal,
    seq: u64,
    trusted: bool,
    decided: Option<(bool, u64)>,
    consumed: bool,
    unauthenticated: bool,
}

/// Authority derived from the log: trusted records, approvals, active contracts, gates.
pub(super) struct Ledger {
    proposals: Vec<ProposalState>,
    /// Latest trusted record per unit: (seq, baseline digest).
    records: BTreeMap<String, (u64, String)>,
    /// Units with a record anywhere in the log, trusted or not.
    any_record: BTreeSet<String>,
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
    /// Initial trusted tool snapshot digest, if snapshotted.
    initial_snapshot: Option<String>,
    /// Active trusted tool snapshot digest, if snapshotted.
    current_snapshot: Option<String>,
    /// Total chained snapshot replacements since `init`.
    snapshot_replacements: u64,
    /// Trusted revealed batch digests per unit: `(seq, baseline_digest, revealed_digest)` in log order.
    revealed: BTreeMap<String, Vec<(u64, String, String)>>,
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
            records: BTreeMap::new(),
            any_record: BTreeSet::new(),
            contracts: BTreeMap::new(),
            historical_contracts: BTreeMap::new(),
            policies: BTreeMap::new(),
            historical_policies: BTreeMap::new(),
            gates: BTreeMap::new(),
            initial_snapshot: None,
            current_snapshot: None,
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
                            let digest = proposal.artifact().to_owned();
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
                            let digest = proposal.artifact().to_owned();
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
                    if approve && entry.proposal.action == Action::SetContract {
                        let unit = &entry.proposal.unit;
                        let prior = ledger.contracts.get(unit).map(|(d, _)| d.clone());
                        // Only a current approval activates the exact candidate.
                        if prior == entry.proposal.prior_contract_digest.clone().flatten() {
                            ledger.contracts.insert(
                                unit.clone(),
                                (entry.proposal.artifact().to_owned(), line.seq),
                            );
                        }
                    } else if approve && entry.proposal.action == Action::SetPolicy {
                        let unit = &entry.proposal.unit;
                        let prior = ledger.policies.get(unit).map(|(d, _)| d.clone());
                        // Only a current approval activates the exact candidate.
                        if prior == entry.proposal.prior_policy_digest.clone().flatten() {
                            ledger.policies.insert(
                                unit.clone(),
                                (entry.proposal.artifact().to_owned(), line.seq),
                            );
                        }
                    }
                }
                Event::Record(event) => {
                    for entry in &event.baselines {
                        ledger.any_record.insert(entry.unit.clone());
                        if !trusted {
                            continue;
                        }
                        let previous = ledger.records.get(&entry.unit).map(|(seq, _)| *seq);
                        match &entry.approval {
                            Some(id) => {
                                let proposal = index
                                    .get(id)
                                    .and_then(|&idx| ledger.proposals.get_mut(idx))
                                    .filter(|p| {
                                        p.allows_rerecord(&entry.unit, previous)
                                            && p.proposal.candidate_digest.as_deref()
                                                == Some(&entry.baseline_digest)
                                    })
                                    .ok_or_else(|| {
                                        invalid("invalid or reused re-record approval")
                                    })?;
                                proposal.consumed = true;
                            }
                            None if previous.is_some() || recovered => {
                                return Err(invalid(
                                    "baseline publication lacks the required approval",
                                ));
                            }
                            None => {}
                        }
                        ledger.records.insert(
                            entry.unit.clone(),
                            (line.seq, entry.baseline_digest.clone()),
                        );
                    }
                }
                Event::Gate(gate) if trusted => {
                    if let (Some(baseline_digest), Some(revealed_digest)) =
                        (&gate.baseline_digest, &gate.revealed_digest)
                    {
                        ledger.revealed.entry(gate.unit.clone()).or_default().push((
                            line.seq,
                            baseline_digest.clone(),
                            revealed_digest.clone(),
                        ));
                    }
                    ledger
                        .gates
                        .insert(gate.unit.clone(), (line.seq, gate.clone()));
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
                    }
                    (Some(current), Some(replaces)) if current == replaces => {
                        ledger.current_snapshot = Some(snapshot.snapshot_digest.clone());
                        ledger.snapshot_replacements += 1;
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
                    ledger.reproduce.clear();
                    ledger.reproduce_seq.clear();
                }
                _ => {}
            }
        }
        Ok(ledger)
    }

    pub(super) fn record(&self, unit: &str) -> Option<(u64, &str)> {
        self.records
            .get(unit)
            .map(|(seq, digest)| (*seq, digest.as_str()))
    }

    pub(super) fn untrusted_record(&self, unit: &str) -> bool {
        self.any_record.contains(unit) && !self.records.contains_key(unit)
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

    pub(super) fn current_snapshot(&self) -> Option<&str> {
        self.current_snapshot.as_deref()
    }

    pub(super) fn snapshot_replacements(&self) -> u64 {
        self.snapshot_replacements
    }

    pub(super) fn tool_provenance(&self, session: &Session) -> ToolProvenance {
        let (origin, reference) = match (&session.tool, &session.manifest) {
            (Some(tool), None) => (ToolOrigin::Installed, tool.clone()),
            (None, Some(manifest)) => (ToolOrigin::Manifest, manifest.clone()),
            _ => unreachable!("validated session specifies tool or manifest"),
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

    /// Trusted revealed batch digests for `unit` matching `baseline_digest`, in log order.
    pub(super) fn revealed_for(&self, unit: &str, baseline_digest: &str) -> Vec<&str> {
        self.revealed
            .get(unit)
            .into_iter()
            .flatten()
            .filter(|(_, b0, _)| b0 == baseline_digest)
            .map(|(_, _, batch)| batch.as_str())
            .collect()
    }

    /// Latest trusted reproduce event and its log sequence for `unit`.
    pub(super) fn reproduce_event(&self, unit: &str) -> Option<(u64, &ReproduceEvent)> {
        self.reproduce
            .get(unit)
            .map(|event| (self.reproduce_seq[unit], event))
    }

    /// Whether any trusted revealed batch for `(unit, baseline_digest)` was logged after `seq`.
    pub(super) fn has_revealed_after(&self, unit: &str, baseline_digest: &str, seq: u64) -> bool {
        self.revealed
            .get(unit)
            .into_iter()
            .flatten()
            .any(|(rseq, b0, _)| b0 == baseline_digest && *rseq > seq)
    }

    pub(super) fn pending_units(&self) -> impl Iterator<Item = &str> {
        self.proposals.iter().filter_map(|entry| {
            (entry.trusted && entry.decided.is_none() && self.proposal_is_current(&entry.proposal))
                .then_some(entry.proposal.unit.as_str())
        })
    }

    pub(super) fn pending_proposal_for(&self, unit: &str) -> Option<&str> {
        self.proposals.iter().find_map(|entry| {
            (entry.trusted
                && entry.decided.is_none()
                && entry.proposal.unit == unit
                && self.proposal_is_current(&entry.proposal))
            .then_some(entry.proposal.id.as_str())
        })
    }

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
            Action::ReRecord => {
                self.record(&proposal.unit).map(|(seq, _)| seq) == proposal.replaces.flatten()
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

    pub(super) fn rerecord(&self, unit: &str, current: Option<u64>) -> Option<&Proposal> {
        self.proposals
            .iter()
            .find(|p| p.allows_rerecord(unit, current))
            .map(|p| &p.proposal)
    }

    pub(super) fn pending_rerecord(
        &self,
        unit: &str,
        current: Option<u64>,
        candidate: &str,
    ) -> Option<&Proposal> {
        self.proposals
            .iter()
            .find(|p| {
                p.trusted
                    && p.decided.is_none()
                    && p.proposal.action == Action::ReRecord
                    && p.proposal.unit == unit
                    && p.proposal.replaces == Some(current)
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

    pub(super) fn is_decided(&self) -> bool {
        self.decided.is_some()
    }

    fn allows_rerecord(&self, unit: &str, current: Option<u64>) -> bool {
        self.trusted
            && matches!(self.decided, Some((true, _)))
            && !self.consumed
            && self.proposal.action == Action::ReRecord
            && self.proposal.unit == unit
            && self.proposal.replaces == Some(current)
            && current.is_none_or(|seq| self.seq > seq)
    }
}
