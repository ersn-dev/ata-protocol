//! Decision modes: accepts the proposals a mode covers, says what each proposal changes, and
//! names who accepted what a report shows (state-and-trust §6.4, verification §4.5).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ProposeResponse};
use ata_types::baseline::BaselineSet;
use ata_types::compare::{CompareReport, Diff, DiffKind, Status};
use ata_types::contract::{CompareSettings, Contract, Rule};
use ata_types::decisions::{
    AcceptedBy, AcceptedProposal, DecisionMode, Decisions, UndecidedProposal,
};
use ata_types::json::canonical_json;
use ata_types::policy::{
    CheckPolicy, CheckScenarios, GateEnvironment, GatePolicy, ToolCheckerSpec, VerificationMode,
};
use ata_types::scenario::Observation;
use ata_types::sides::DiscoveredUnit;
use ata_types::state::{Action, Decision, Event, Proposal};

use crate::compare::expectation_diffs;
use crate::context::{Context, readable};
use crate::gate::resolve_effective_checks;
use crate::ledger::staged_object;
use crate::plan::without;
use crate::{Kernel, invalid};

/// The one line that replaces the changes of a proposal whose documents are lost.
const UNREADABLE: &str = "what this proposal changes cannot be read";

/// Reported beside the changed checks of a policy when the tool's own checks cannot be loaded.
pub(crate) const UNKNOWN_DEFAULT_CHECKS: &str =
    "whether this changes a default check of the tool cannot be told";

/// Who accepted each rule and each relaxed setting of the contract in force.
#[derive(Default)]
pub(crate) struct Acceptance {
    rules: BTreeMap<String, AcceptedBy>,
    /// In the order of [`relaxed`]; `None` for a setting that is exact.
    settings: [Option<AcceptedBy>; 3],
    /// The contract in force, unless it is lost.
    contract: Option<Contract>,
}

impl Acceptance {
    /// Everything in `contract` accepted by one party.
    fn of(contract: &Contract, by: AcceptedBy) -> Self {
        Self::default().revise(None, contract, by)
    }

    /// `by` accepted `new` in place of `old`; what stays the same keeps who accepted it.
    fn revise(&self, old: Option<&Contract>, new: &Contract, by: AcceptedBy) -> Self {
        let kept = |rule: &Rule| {
            old?.rules
                .iter()
                .find(|old| old.id == rule.id && same_rule(old, rule))
                .and_then(|old| self.rules.get(&old.id).copied())
        };
        let mut settings = [None; 3];
        for (index, relaxed) in relaxed(new.compare).into_iter().enumerate() {
            if relaxed {
                settings[index] = self.settings[index].or(Some(by));
            }
        }
        Self {
            rules: new
                .rules
                .iter()
                .map(|rule| (rule.id.clone(), kept(rule).unwrap_or(by)))
                .collect(),
            settings,
            contract: None,
        }
    }

    /// Name who accepted the differences that each outcome of `report` accepts.
    pub(crate) fn stamp(&self, report: &mut CompareReport) {
        for point in &mut report.points {
            for outcome in &mut point.outcomes {
                if !outcome.accepts_difference() {
                    continue;
                }
                outcome.accepted_by = match &outcome.rule_id {
                    Some(id) if outcome.status == Status::MeetsNewExpectation => {
                        // A relaxed setting may hide that the target misses the expectation.
                        let missed = self.missed_expectation(id, point.target.as_ref());
                        named_first(self.rules.get(id).copied().into_iter().chain(missed))
                    }
                    Some(id) if outcome.status == Status::MeetsRequirement => {
                        // A baseline-free requirement has differences only when a relaxed setting
                        // hides that the target misses its expectation.
                        self.missed_expectation(id, point.target.as_ref())
                            .or_else(|| named_first(self.relaxed_for(&outcome.differences)))
                    }
                    Some(id) if outcome.status != Status::Match => self.rules.get(id).copied(),
                    // Equal under the contract's settings: a relaxed one hides the difference.
                    _ => named_first(self.relaxed_for(&outcome.differences)),
                };
            }
        }
    }

    /// Who relaxed the settings that hide `differences`.
    fn relaxed_for(&self, differences: &[Diff]) -> impl Iterator<Item = AcceptedBy> {
        differences
            .iter()
            .filter_map(|diff| self.settings[setting(diff)])
    }

    /// Who relaxed the settings without which `target` would not meet the rule's expectation.
    fn missed_expectation(&self, rule: &str, target: Option<&Observation>) -> Option<AcceptedBy> {
        if self.settings.iter().all(Option::is_none) {
            return None;
        }
        let rules = &self.contract.as_ref()?.rules;
        let rule = rules.iter().find(|candidate| candidate.id == rule)?;
        named_first(self.relaxed_for(&expectation_diffs(rule, target?)))
    }
}

/// The one of several deciders that a report names: a mode before the tool, the tool before
/// the user.
fn named_first(deciders: impl Iterator<Item = AcceptedBy>) -> Option<AcceptedBy> {
    deciders.max_by_key(|by| match by {
        AcceptedBy::User => 0,
        AcceptedBy::Tool => 1,
        AcceptedBy::Auto | AcceptedBy::Skip => 2,
    })
}

/// Which settings are relaxed: key order, messages, native error names.
fn relaxed(settings: CompareSettings) -> [bool; 3] {
    [
        !settings.key_order,
        !settings.messages,
        !settings.error_native,
    ]
}

/// The setting, in the order of [`relaxed`], that can hide `diff`.
fn setting(diff: &Diff) -> usize {
    match diff.kind {
        DiffKind::Message => 1,
        DiffKind::ErrorKind if diff.path.ends_with(".result.error.native") => 2,
        _ => 0,
    }
}

impl Kernel {
    /// Append the approval of a proposal that was just checked, by the user or under `mode`,
    /// and what follows an approved removal.
    pub(super) fn approve(
        &self,
        ctx: &mut Context,
        proposal: &Proposal,
        mode: Option<DecisionMode>,
    ) -> Result<Decision, ApiError> {
        let decision = Decision {
            proposal: proposal.id.clone(),
            proposal_digest: proposal.digest(),
            at: self.clock.now(),
            mode,
        };
        ctx.tx
            .commit(Event::Approve(decision.clone()), Vec::new())?;
        ctx.refresh()?;
        if proposal.action == Action::RemoveInputs {
            self.complete_removal(ctx, &proposal.unit)?;
        }
        Ok(decision)
    }

    /// Accept a proposal that this call made for the current state, if the mode does.
    pub(super) fn accept_new(
        &self,
        ctx: &mut Context,
        proposal: Proposal,
    ) -> Result<ProposeResponse, ApiError> {
        let mode = ctx.history.mode;
        let rejected_before = ctx.ledger.last_rejected(&proposal.unit).map(str::to_owned);
        let blocked_by_rerecord =
            proposal.action == Action::RemoveInputs && has_approved_rerecord(ctx, &proposal.unit)?;
        let decision = if !blocked_by_rerecord && ctx.ledger.accepts(mode, &proposal) {
            Some(self.approve(ctx, &proposal, Some(mode))?)
        } else {
            None
        };
        Ok(ProposeResponse {
            proposal,
            decision,
            rejected_before,
        })
    }

    /// The waiting proposals of `unit`, or of all units, that `mode` accepts, in the order in
    /// which it does. This alone decides it, for the preview and for the acceptance.
    pub(super) fn acceptable(
        &self,
        ctx: &Context,
        mode: DecisionMode,
        unit: Option<&str>,
    ) -> Result<Vec<Proposal>, ApiError> {
        if mode == DecisionMode::Ask {
            return Ok(Vec::new());
        }
        let mut candidates = Vec::new();
        for proposal in ctx.waiting(unit)? {
            if ctx.ledger.accepts(mode, proposal) && ctx.changes_are_readable(proposal)? {
                candidates.push(proposal);
            }
        }
        let mut selected = Vec::new();
        let mut inputs: BTreeMap<&str, ActiveInputs> = BTreeMap::new();
        for proposal in &candidates {
            let fits = match (proposal.action, &proposal.scenario_ids) {
                (Action::RemoveInputs, Some(ids)) => {
                    let active = ActiveInputs::of(&mut inputs, ctx, &proposal.unit)?;
                    !active.has_rerecord && active.remove(ids)
                }
                (Action::ReRecord, _) => {
                    let active = ActiveInputs::of(&mut inputs, ctx, &proposal.unit)?;
                    let fits = !active.changed && !ctx.ledger.is_superseded(proposal, &candidates);
                    if fits {
                        active.has_rerecord = true;
                    }
                    fits
                }
                _ => !ctx.ledger.is_superseded(proposal, &candidates),
            };
            if fits {
                selected.push((*proposal).clone());
            }
        }
        Ok(selected)
    }

    /// Accept the waiting proposals of `unit`, or of all units, that the mode in force accepts.
    pub(super) fn accept_waiting(
        &self,
        ctx: &mut Context,
        unit: Option<&str>,
    ) -> Result<Vec<Decision>, ApiError> {
        let mode = ctx.history.mode;
        let mut accepted = Vec::new();
        for proposal in self.acceptable(ctx, mode, unit)? {
            self.complete_removal(ctx, &proposal.unit)?;
            accepted.push(self.approve(ctx, &proposal, Some(mode))?);
        }
        Ok(accepted)
    }

    /// Finish what an interrupted command left for `unit`: publish an approved removal, and
    /// accept what the mode covers. Every command that writes to the unit starts here.
    pub(super) fn finish_interrupted(&self, ctx: &mut Context, unit: &str) -> Result<(), ApiError> {
        self.complete_removal(ctx, unit)?;
        self.accept_waiting(ctx, Some(unit)).map(drop)
    }

    /// The contract that the tool's defaults stand for.
    fn tool_contract(&self, unit: &DiscoveredUnit) -> Contract {
        self.tool_contract_for(&unit.id, Some(&unit.source))
    }

    /// The contract that the tool's defaults stand for, or the implicit exact contract when the
    /// unit is no longer discovered.
    fn tool_contract_for(&self, unit_id: &str, source: Option<&str>) -> Contract {
        Contract::implicit_with_rules(
            unit_id,
            source
                .and_then(|s| self.target.default_compare(s))
                .unwrap_or_default(),
            source
                .map(|s| self.target.default_may_differ(s))
                .unwrap_or_default(),
        )
    }

    /// Who accepted each part of the unit's contract in force. An approval by the user covers
    /// the whole document; one under a mode covers what it added or changed.
    pub(crate) fn contract_acceptance(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
    ) -> Result<Acceptance, ApiError> {
        let mut in_force = Some(self.tool_contract(unit));
        let mut acceptance = in_force
            .as_ref()
            .map(|contract| Acceptance::of(contract, AcceptedBy::Tool))
            .unwrap_or_default();
        for entry in ctx.ledger.accepted(&unit.id) {
            if entry.proposal.action != Action::SetContract {
                continue;
            }
            // After a lost document everything counts as new.
            let next = readable(ctx.contract_object(staged_object(entry.proposal)))?;
            acceptance = match &next {
                None => Acceptance::default(),
                Some(new) if entry.by == AcceptedBy::User => Acceptance::of(new, entry.by),
                Some(new) => acceptance.revise(in_force.as_ref(), new, entry.by),
            };
            in_force = next;
        }
        acceptance.contract = in_force;
        Ok(acceptance)
    }

    /// The decisions behind the unit's evidence, without the differences of a gate.
    pub(crate) fn decisions(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
    ) -> Result<Decisions, ApiError> {
        let trusted = ctx.history.trusted_from.is_some();
        let mut accepted = Vec::new();
        for entry in ctx.ledger.accepted(&unit.id) {
            accepted.push(AcceptedProposal {
                proposal: entry.proposal.id.clone(),
                action: entry.proposal.action,
                accepted_by: entry.by,
                at: entry.at.to_owned(),
                reason: entry.proposal.reason.clone(),
                // A removed input is no longer hidden.
                changes: self.proposed_changes(
                    ctx,
                    unit,
                    entry.proposal,
                    entry.proposal.action == Action::RemoveInputs,
                )?,
            });
        }
        let mut undecided = Vec::new();
        for proposal in ctx.waiting(Some(&unit.id))? {
            undecided.push(UndecidedProposal {
                proposal: proposal.id.clone(),
                action: proposal.action,
                reason: proposal.reason.clone(),
                changes: self.proposed_changes(ctx, unit, proposal, false)?,
                rejected_before: ctx.ledger.last_rejected(&unit.id).map(str::to_owned),
            });
        }
        Ok(Decisions {
            mode: ctx.history.mode,
            mode_changes: ctx
                .history
                .events
                .iter()
                .filter(|line| ctx.history.trusts(line.seq))
                .filter_map(|line| match &line.event {
                    Event::Mode(change) => Some(change.clone()),
                    _ => None,
                })
                .collect(),
            recovered: ctx.history.recovery.filter(|_| trusted),
            accepted,
            undecided,
            differences: None,
        })
    }

    /// What `proposal` changes in the state it replaces, one line each. A `re-record` proposal
    /// says it in its reason. Quotes no recorded result, since an agent reads it too, and names
    /// a recorded input only with `name_inputs`, since it may be hidden.
    fn proposed_changes(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        proposal: &Proposal,
        name_inputs: bool,
    ) -> Result<Option<Vec<String>>, ApiError> {
        let lines = match proposal.action {
            Action::ReRecord => return Ok(None),
            Action::RemoveInputs => {
                let ids = proposal.scenario_ids.as_deref().unwrap_or_default();
                match ids.len() {
                    _ if name_inputs => {
                        ids.iter().map(|id| format!("removed input {id}")).collect()
                    }
                    1 => vec!["removes 1 input".into()],
                    n => vec![format!("removes {n} inputs")],
                }
            }
            Action::SetContract => match self.contracts(ctx, unit, proposal)? {
                (Some(old), Some(new)) => {
                    let mut unnamed = BTreeSet::new();
                    if !name_inputs && !(old.scenarios.is_empty() && new.scenarios.is_empty()) {
                        // A former requirement that was recorded since may be hidden.
                        let requirements = old.scenarios.iter().chain(&new.scenarios);
                        unnamed = requirements.map(|s| s.scenario_id.clone()).collect();
                        if let Some(baseline) = readable(ctx.active_baseline(&unit.id))? {
                            unnamed.retain(|id| {
                                baseline.as_ref().is_some_and(|baseline| baseline.knows(id))
                            });
                        }
                    }
                    contract_changes(&old, &new, name_inputs, &unnamed)
                }
                _ => vec![UNREADABLE.into()],
            },
            Action::SetPolicy => match self.policies(ctx, unit, proposal)? {
                (Some(old), Some(new)) => self.policy_changes(unit, &old, &new),
                _ => vec![UNREADABLE.into()],
            },
        };
        Ok(Some(lines))
    }

    /// The contract that `proposal` replaces, defaults of the tool included, and the one it
    /// asks for; `None` for a lost document.
    fn contracts(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        proposal: &Proposal,
    ) -> Result<(Option<Contract>, Option<Contract>), ApiError> {
        let old = match proposal
            .prior_contract_digest
            .as_ref()
            .and_then(Option::as_ref)
        {
            Some(prior) => readable(ctx.contract_object(prior))?,
            None => Some(self.tool_contract(unit)),
        };
        Ok((old, readable(ctx.contract_object(staged_object(proposal)))?))
    }

    /// The policy that `proposal` replaces and the one it asks for; `None` for a lost document.
    fn policies(
        &self,
        ctx: &Context,
        unit: &DiscoveredUnit,
        proposal: &Proposal,
    ) -> Result<(Option<GatePolicy>, Option<GatePolicy>), ApiError> {
        let old = match proposal
            .prior_policy_digest
            .as_ref()
            .and_then(Option::as_ref)
        {
            Some(prior) => readable(ctx.policy_object(prior))?,
            None => Some(GatePolicy::implicit(&unit.id)),
        };
        Ok((old, readable(ctx.policy_object(staged_object(proposal)))?))
    }

    /// What is still in force in `proposal` that was accepted under a mode since the user last
    /// approved the unit's contract or policy; an approval of `proposal` makes it the user's, so
    /// the review shows it.
    pub(crate) fn accepted_without_user(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let source = ctx.unit(&proposal.unit).ok().map(|unit| unit.source);
        match proposal.action {
            Action::SetContract => {
                self.accepted_contract_without_user(ctx, proposal, source.as_deref())
            }
            Action::SetPolicy => {
                self.accepted_policy_without_user(ctx, proposal, source.as_deref())
            }
            Action::ReRecord | Action::RemoveInputs => Ok(Vec::new()),
        }
    }

    fn accepted_contract_without_user(
        &self,
        ctx: &Context,
        proposal: &Proposal,
        source: Option<&str>,
    ) -> Result<Vec<String>, ApiError> {
        let mut in_force = Some(self.tool_contract_for(&proposal.unit, source));
        let mut rule_origin: BTreeMap<String, (AcceptedBy, String, &'static str)> = BTreeMap::new();
        let mut setting_origin: [Option<(AcceptedBy, String)>; 3] = [None, None, None];
        let mut req_origin: BTreeMap<String, (AcceptedBy, String)> = BTreeMap::new();
        let mut lost_notes: Vec<String> = Vec::new();
        for entry in ctx.ledger.accepted(&proposal.unit) {
            if entry.proposal.id == proposal.id {
                break;
            }
            if entry.proposal.action != Action::SetContract {
                continue;
            }
            let next = readable(ctx.contract_object(staged_object(entry.proposal)))?;
            if entry.by == AcceptedBy::User {
                rule_origin.clear();
                setting_origin = [None, None, None];
                req_origin.clear();
                lost_notes.clear();
                in_force = next;
                continue;
            }
            let Some(mode) = mode_str(entry.by) else {
                continue;
            };
            let Some(new) = next else {
                rule_origin.clear();
                setting_origin = [None, None, None];
                req_origin.clear();
                lost_notes.push(format!(
                    "accepted under {mode} in {}: {UNREADABLE}",
                    entry.proposal.id
                ));
                in_force = None;
                continue;
            };
            let mut next_rules = BTreeMap::new();
            for rule in &new.rules {
                let old_rule = in_force
                    .as_ref()
                    .and_then(|old| old.rules.iter().find(|r| r.id == rule.id));
                match old_rule {
                    Some(old) if same_rule(old, rule) => {
                        if let Some(origin) = rule_origin.get(&rule.id) {
                            next_rules.insert(rule.id.clone(), origin.clone());
                        }
                    }
                    Some(_) => {
                        next_rules.insert(
                            rule.id.clone(),
                            (entry.by, entry.proposal.id.clone(), "changed rule"),
                        );
                    }
                    None => {
                        next_rules.insert(
                            rule.id.clone(),
                            (entry.by, entry.proposal.id.clone(), "added rule"),
                        );
                    }
                }
            }
            rule_origin = next_rules;
            let old_relaxed = in_force
                .as_ref()
                .map_or([false; 3], |old| relaxed(old.compare));
            for (index, is_relaxed) in relaxed(new.compare).into_iter().enumerate() {
                if is_relaxed {
                    if setting_origin[index].is_none() && !old_relaxed[index] {
                        setting_origin[index] = Some((entry.by, entry.proposal.id.clone()));
                    }
                } else {
                    setting_origin[index] = None;
                }
            }
            let mut next_reqs = BTreeMap::new();
            for scenario in &new.scenarios {
                let existed = in_force.as_ref().is_some_and(|old| {
                    old.scenarios
                        .iter()
                        .any(|s| s.scenario_id == scenario.scenario_id)
                });
                if existed {
                    if let Some(origin) = req_origin.get(&scenario.scenario_id) {
                        next_reqs.insert(scenario.scenario_id.clone(), origin.clone());
                    }
                } else {
                    next_reqs.insert(
                        scenario.scenario_id.clone(),
                        (entry.by, entry.proposal.id.clone()),
                    );
                }
            }
            req_origin = next_reqs;
            in_force = Some(new);
        }

        let candidate = readable(ctx.contract_object(staged_object(proposal)))?;
        let mut lines = lost_notes;
        let Some(effective) = candidate.as_ref().or(in_force.as_ref()) else {
            return Ok(lines);
        };
        let names = [
            "map key order is",
            "error messages are",
            "native error names are",
        ];
        for (index, is_relaxed) in relaxed(effective.compare).into_iter().enumerate() {
            if is_relaxed
                && let Some((by, pid)) = &setting_origin[index]
                && let Some(mode) = mode_str(*by)
            {
                lines.push(format!(
                    "accepted under {mode} in {pid}: relaxed: {} no longer compared",
                    names[index]
                ));
            }
        }
        for rule in &effective.rules {
            // Skip rules being replaced/modified by this proposal itself; the diff already shows them.
            if candidate.is_some()
                && let Some(active) = &in_force
                && !active
                    .rules
                    .iter()
                    .any(|old| old.id == rule.id && same_rule(old, rule))
            {
                continue;
            }
            if let Some((by, pid, verb)) = rule_origin.get(&rule.id)
                && let Some(mode) = mode_str(*by)
            {
                let scenario = match &rule.scenario {
                    Some(id) => format!("input {id}"),
                    None => "every input".into(),
                };
                let expecting = rule.expected_json.as_ref().map_or_else(String::new, |e| {
                    format!(
                        " expecting {}",
                        canonical_json(e).expect("expectations are canonicalizable")
                    )
                });
                lines.push(format!(
                    "accepted under {mode} in {pid}: {verb} {:?}: {} {} in {scenario}{expecting}",
                    rule.id,
                    rule.category.as_str(),
                    rule.path.render(),
                ));
            }
        }
        for scenario in &effective.scenarios {
            if let Some((by, pid)) = req_origin.get(&scenario.scenario_id)
                && let Some(mode) = mode_str(*by)
            {
                lines.push(format!(
                    "accepted under {mode} in {pid}: new requirement: input {}, whose result on the original is not recorded",
                    scenario.scenario_id
                ));
            }
        }
        Ok(lines)
    }

    fn accepted_policy_without_user(
        &self,
        ctx: &Context,
        proposal: &Proposal,
        source: Option<&str>,
    ) -> Result<Vec<String>, ApiError> {
        let mut last_user = Some(GatePolicy::implicit(&proposal.unit));
        let mut in_force = last_user.clone();
        let mut mode_proposals: Vec<(AcceptedBy, String)> = Vec::new();
        let mut lost_notes: Vec<String> = Vec::new();
        for entry in ctx.ledger.accepted(&proposal.unit) {
            if entry.proposal.id == proposal.id {
                break;
            }
            if entry.proposal.action != Action::SetPolicy {
                continue;
            }
            let next = readable(ctx.policy_object(staged_object(entry.proposal)))?;
            if entry.by == AcceptedBy::User {
                last_user = next.clone();
                in_force = next;
                mode_proposals.clear();
                lost_notes.clear();
                continue;
            }
            if let Some(mode) = mode_str(entry.by) {
                mode_proposals.push((entry.by, entry.proposal.id.clone()));
                if next.is_none() {
                    lost_notes.push(format!(
                        "accepted under {mode} in {}: {UNREADABLE}",
                        entry.proposal.id
                    ));
                }
                in_force = next;
            }
        }
        let Some((last_by, last_pid)) = mode_proposals.last() else {
            return Ok(Vec::new());
        };
        let mode = mode_str(*last_by).expect("mode_proposals only holds mode acceptances");
        let candidate = readable(ctx.policy_object(staged_object(proposal)))?;
        let effective = candidate.as_ref().or(in_force.as_ref());
        let mut lines = lost_notes;
        match (&last_user, &in_force, effective) {
            (Some(user), Some(active), Some(cand)) => {
                let from_user_to_active = self.policy_changes_for(source, user, active);
                let from_user_to_cand = self.policy_changes_for(source, user, cand);
                let cand_keys: BTreeSet<String> = from_user_to_cand
                    .iter()
                    .map(|line| policy_change_key(line))
                    .collect();
                for change in from_user_to_active {
                    if cand_keys.contains(&policy_change_key(&change)) {
                        lines.push(format!("accepted under {mode} in {last_pid}: {change}"));
                    }
                }
            }
            _ if lines.is_empty() => {
                lines.push(format!("accepted under {mode} in {last_pid}: {UNREADABLE}"));
            }
            _ => {}
        }
        Ok(lines)
    }

    /// What changes between two policies, defaults of the tool included, one line each.
    fn policy_changes(
        &self,
        unit: &DiscoveredUnit,
        old: &GatePolicy,
        new: &GatePolicy,
    ) -> Vec<String> {
        self.policy_changes_for(Some(&unit.source), old, new)
    }

    fn policy_changes_for(
        &self,
        source: Option<&str>,
        old: &GatePolicy,
        new: &GatePolicy,
    ) -> Vec<String> {
        let tool = source
            .and_then(|s| self.target.default_policy(s))
            .unwrap_or_default();
        let mut changes = Vec::new();
        let mut change = |weaker: bool, name: &str, old: String, new: String| {
            if old != new {
                changes.push(format!("{}{name} {old} -> {new}", weakened(weaker)));
            }
        };
        let hidden = |policy: &GatePolicy| match policy.is_implicit() {
            true => tool.hidden_count.unwrap_or(0),
            false => policy.hidden_count,
        };
        change(
            hidden(new) < hidden(old),
            "hidden_count",
            hidden(old).to_string(),
            hidden(new).to_string(),
        );
        // Without a policy, up to that many are drawn and none are required.
        let sealed = |policy: &GatePolicy| policy.sealed.map(|sealed| sealed.batch_size);
        let drawn = |size: Option<u64>| {
            size.or(tool.sealed.and_then(|sealed| sealed.batch_size))
                .unwrap_or(10)
        };
        let name = |size: Option<u64>| match size {
            Some(size) => size.to_string(),
            None => format!("up to {}", drawn(None)),
        };
        change(
            drawn(sealed(new)) < drawn(sealed(old))
                || sealed(new).is_none() && sealed(old).is_some_and(|size| size > 0),
            "sealed.batch_size",
            name(sealed(old)),
            name(sealed(new)),
        );
        let environment =
            |policy: &GatePolicy| policy.environment.unwrap_or(GateEnvironment::Local);
        change(
            environment(old) == GateEnvironment::Separate,
            "environment",
            environment(old).as_str().into(),
            environment(new).as_str().into(),
        );
        let ignore = |policy: &GatePolicy| match &policy.copy_scan {
            Some(scan) => scan.ignore.clone(),
            None => tool.copy_scan_ignore().to_vec(),
        };
        let (old_ignore, new_ignore) = (ignore(old), ignore(new));
        change(
            new_ignore.iter().any(|path| !old_ignore.contains(path)),
            "copy_scan.ignore",
            format!("[{}]", old_ignore.join(", ")),
            format!("[{}]", new_ignore.join(", ")),
        );
        let tool_checkers = self.target.default_checkers();
        let checks = check_changes(tool_checkers.as_deref().unwrap_or_default(), old, new);
        changes.extend(checks.iter().map(CheckChange::line));
        if tool_checkers.is_err() && !checks.is_empty() {
            changes.push(UNKNOWN_DEFAULT_CHECKS.into());
        }
        changes
    }
}

/// The active inputs of one unit while a mode accepts its proposals one after another.
struct ActiveInputs {
    /// `None` when there is no baseline or it is damaged; then no removal is accepted.
    set: Option<BaselineSet>,
    /// Whether a removal has replaced the baseline that is active now.
    changed: bool,
    /// Whether an approved or already-selected `re-record` awaits publication on this unit.
    has_rerecord: bool,
}

impl ActiveInputs {
    fn of<'a, 'u>(
        units: &'a mut BTreeMap<&'u str, Self>,
        ctx: &Context,
        unit: &'u str,
    ) -> Result<&'a mut Self, ApiError> {
        match units.entry(unit) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => Ok(entry.insert(Self::now(ctx, unit)?)),
        }
    }

    /// As they are once an approved removal that was interrupted is published.
    fn now(ctx: &Context, unit: &str) -> Result<Self, ApiError> {
        let set = match ctx.damaged_baseline(unit)? {
            Some(_) => None,
            None => ctx.active_baseline(unit)?.map(|baseline| baseline.set),
        };
        let mut inputs = Self {
            set,
            changed: false,
            has_rerecord: has_approved_rerecord(ctx, unit)?,
        };
        let approved = ctx.ledger.approved(unit, Action::RemoveInputs).next();
        if let Some(ids) = approved.and_then(|approved| approved.scenario_ids.as_ref())
            && inputs.set.is_some()
            && !inputs.remove(ids)
        {
            return Err(invalid(
                "an approved removal does not fit the active baseline",
            ));
        }
        Ok(inputs)
    }

    /// Take these inputs out, if all of them are there and another one is left.
    fn remove(&mut self, ids: &[String]) -> bool {
        let Some(kept) = self.set.as_ref().and_then(|set| without(set, ids)) else {
            return false;
        };
        self.set = Some(kept);
        self.changed = true;
        true
    }
}

/// Whether the unit already has a current approved `re-record` whose candidate can be read.
fn has_approved_rerecord(ctx: &Context, unit: &str) -> Result<bool, ApiError> {
    for approved in ctx.ledger.approved(unit, Action::ReRecord) {
        if readable(ctx.baseline_set(staged_object(approved)))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn mode_str(by: AcceptedBy) -> Option<&'static str> {
    match by {
        AcceptedBy::Auto => Some("auto"),
        AcceptedBy::Skip => Some("skip"),
        AcceptedBy::User | AcceptedBy::Tool => None,
    }
}

/// Identifies which policy field or check a `policy_changes` line describes.
fn policy_change_key(line: &str) -> String {
    let rest = line.strip_prefix("weakened: ").unwrap_or(line);
    for field in [
        "hidden_count",
        "sealed.batch_size",
        "environment",
        "copy_scan.ignore",
    ] {
        if rest.starts_with(field) {
            return field.to_owned();
        }
    }
    if let Some((_, after)) = rest.split_once(" check ") {
        return format!("check {after}");
    }
    rest.to_owned()
}

/// How a line about a policy starts.
const fn weakened(weaker: bool) -> &'static str {
    if weaker { "weakened: " } else { "" }
}

/// One check of the gate that a policy proposal adds, changes or removes.
pub(crate) struct CheckChange {
    pub(crate) name: String,
    /// `None` for a check that is added.
    pub(crate) old: Option<CheckPolicy>,
    /// `None` for a check that is removed.
    pub(crate) new: Option<CheckPolicy>,
    pub(crate) weaker: bool,
    /// Whether this is so only in strict mode, which also runs the tool's optional checks.
    pub(crate) strict_only: bool,
}

impl CheckChange {
    pub(crate) fn line(&self) -> String {
        let what = match (&self.old, &self.new) {
            (None, _) => "added",
            (_, None) => "removed",
            _ => "changed",
        };
        let mode = if self.strict_only {
            " in strict mode"
        } else {
            ""
        };
        format!(
            "{}{what} check {:?}{mode}",
            weakened(self.weaker),
            self.name
        )
    }
}

/// How the checks that a gate runs differ under two policies, the tool's own checks included.
/// Of strict mode only what gets weaker there alone.
pub(crate) fn check_changes(
    tool: &[ToolCheckerSpec],
    old: &GatePolicy,
    new: &GatePolicy,
) -> Vec<CheckChange> {
    let mut changes: Vec<CheckChange> = Vec::new();
    for mode in [VerificationMode::Default, VerificationMode::Strict] {
        let strict_only = mode == VerificationMode::Strict;
        let (before, _) = resolve_effective_checks(tool, old, mode);
        let (mut after, _) = resolve_effective_checks(tool, new, mode);
        for (name, old) in before {
            // A check that another one covers under a new name is not lost.
            let covered = |new: &CheckPolicy| !weaker_check(&old, new);
            let weaker = match after.get(&name) {
                Some(new) => !covered(new),
                None => !after.values().any(covered),
            };
            let listed = |change: &CheckChange| change.name == name && change.weaker;
            if strict_only && (!weaker || changes.iter().any(listed)) {
                continue;
            }
            let new = after.get(&name).cloned();
            if new.as_ref() != Some(&old) {
                changes.push(CheckChange {
                    name,
                    old: Some(old),
                    new,
                    weaker,
                    strict_only,
                });
            }
        }
        if !strict_only {
            let (known, _) = resolve_effective_checks(tool, old, mode);
            after.retain(|name, _| !known.contains_key(name));
            changes.extend(after.into_iter().map(|(name, new)| CheckChange {
                name,
                old: None,
                new: Some(new),
                weaker: false,
                strict_only,
            }));
        }
    }
    changes
}

/// Whether a check that `new` replaces asked for more, or for something else.
fn weaker_check(old: &CheckPolicy, new: &CheckPolicy) -> bool {
    old.kind != new.kind
        || old.checker != new.checker
        || old.bound.iter().any(|key| !new.bound.contains(key))
        || match (&old.scenarios, &new.scenarios) {
            (_, CheckScenarios::Selection) => false,
            (CheckScenarios::Selection, CheckScenarios::Explicit(_)) => true,
            (CheckScenarios::Explicit(old), CheckScenarios::Explicit(new)) => {
                old.iter().any(|id| !new.contains(id))
            }
        }
}

/// Whether two rules say the same, whatever their ids.
fn same_rule(a: &Rule, b: &Rule) -> bool {
    a.category == b.category
        && a.path == b.path
        && a.scenario == b.scenario
        && a.expected_json == b.expected_json
}

/// Without `name_inputs`, no line says which recorded input a rule selects. No line names a
/// requirement in `unnamed`.
fn contract_changes(
    old: &Contract,
    new: &Contract,
    name_inputs: bool,
    unnamed: &BTreeSet<String>,
) -> Vec<String> {
    let mut lines = Vec::new();
    let names = [
        "map key order is",
        "error messages are",
        "native error names are",
    ];
    let settings = relaxed(old.compare).into_iter().zip(relaxed(new.compare));
    for (name, change) in names.into_iter().zip(settings) {
        match change {
            (false, true) => lines.push(format!("relaxed: {name} no longer compared")),
            (true, false) => lines.push(format!("restored: {name} compared again")),
            _ => {}
        }
    }
    let describe = |rule: &Rule| {
        let scenario = match &rule.scenario {
            Some(id) if name_inputs => format!("input {id}"),
            Some(_) => "one input".into(),
            None => "every input".into(),
        };
        let path = rule.path.render();
        format!("{} {path} in {scenario}", rule.category.as_str())
    };
    for rule in &new.rules {
        let id = &rule.id;
        match old.rules.iter().find(|old| old.id == *id) {
            None => lines.push(format!("added rule {id:?}: {}", describe(rule))),
            Some(old) if same_rule(old, rule) => {}
            Some(old) => {
                let (from, mut to) = (describe(old), describe(rule));
                if old.scenario != rule.scenario && from == to {
                    to = "the same in another input".into();
                }
                lines.push(if from == to {
                    format!("changed rule {id:?}: {to}, with another expectation")
                } else {
                    format!("changed rule {id:?}: {from} -> {to}")
                });
            }
        }
    }
    for rule in &old.rules {
        if !new.rules.iter().any(|new| new.id == rule.id) {
            lines.push(format!("removed rule {:?}: {}", rule.id, describe(rule)));
        }
    }
    let requires = |contract: &Contract, id: &str| {
        let mut scenarios = contract.scenarios.iter();
        scenarios.any(|scenario| scenario.scenario_id == id)
    };
    let input = |id: &String| match unnamed.contains(id) {
        true => "one input".into(),
        false => format!("input {id}"),
    };
    for scenario in &new.scenarios {
        let id = &scenario.scenario_id;
        if !requires(old, id) {
            lines.push(format!(
                "new requirement: {}, whose result on the original is not recorded",
                input(id)
            ));
        }
    }
    for scenario in &old.scenarios {
        let id = &scenario.scenario_id;
        if !requires(new, id) {
            lines.push(format!("dropped requirement: {}", input(id)));
        }
    }
    lines
}
