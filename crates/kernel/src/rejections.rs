//! What the user rejected: tells whether a proposal asks for it again, which no decision mode
//! accepts (state-and-trust §6.4).

use std::cmp::Reverse;
use std::collections::BTreeSet;

use ata_types::api::ApiError;
use ata_types::contract::{Category, Contract, Rule};
use ata_types::policy::GatePolicy;
use ata_types::state::{Action, Proposal};

use crate::Kernel;
use crate::context::{Context, readable};
use crate::decisions::{relaxed, same_rule};
use crate::ledger::staged_object;

impl Kernel {
    /// The proposal that the user rejected last and whose change `proposal` asks for again,
    /// unless the user approved that change since. What cannot be read counts as asked again.
    pub(super) fn rejected_before(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Option<String>, ApiError> {
        let ledger = &ctx.ledger;
        let since = |action, seq| -> Vec<&Proposal> {
            ledger
                .approved_by_user_since(&proposal.unit, action, seq)
                .collect()
        };
        // A rule that names an input and the removal of that input can hide the same result.
        let other = match proposal.action {
            Action::SetContract => Some(Action::RemoveInputs),
            Action::RemoveInputs => Some(Action::SetContract),
            Action::SetPolicy | Action::ReRecord => None,
        };
        let mut refusals = ledger.rejected(&proposal.unit, proposal.action);
        if let Some(other) = other {
            refusals.extend(ledger.rejected(&proposal.unit, other));
            refusals.sort_unstable_by_key(|(seq, _)| Reverse(*seq));
        }
        for (seq, rejected) in refusals {
            let approved = since(proposal.action, seq);
            let again = match (proposal.action, rejected.action) {
                (Action::SetContract, Action::RemoveInputs) => {
                    let removals = since(Action::RemoveInputs, seq);
                    self.names_kept_input(ctx, proposal, rejected, &approved, &removals)?
                }
                (Action::RemoveInputs, Action::SetContract) => {
                    let contracts = since(Action::SetContract, seq);
                    self.names_kept_input(ctx, rejected, proposal, &contracts, &approved)?
                }
                (Action::SetContract, _) => {
                    self.same_leniency(ctx, proposal, rejected, &approved)?
                }
                (Action::SetPolicy, _) => {
                    self.same_weakening(ctx, proposal, rejected, &approved)?
                }
                (Action::RemoveInputs, _) => {
                    let allowed = removed(&approved);
                    let asked = removed(&[proposal]);
                    removed(&[rejected])
                        .iter()
                        .any(|id| asked.contains(id) && !allowed.contains(id))
                }
                (Action::ReRecord, _) => same_original(ctx, proposal, rejected, &approved)?,
            };
            if again {
                return Ok(Some(rejected.id.clone()));
            }
        }
        Ok(None)
    }

    /// Whether a rule that `contract` adds or changes names an input of `removal`, one of which
    /// the user rejected, without an approval since in `contracts` or `removals`.
    fn names_kept_input(
        &self,
        ctx: &Context,
        contract: &Proposal,
        removal: &Proposal,
        contracts: &[&Proposal],
        removals: &[&Proposal],
    ) -> Result<bool, ApiError> {
        let Ok(unit) = ctx.unit(&contract.unit) else {
            return Ok(true);
        };
        let Some(mut asked) = Leniency::of(self.contracts(ctx, &unit, contract)?) else {
            return Ok(true);
        };
        for approved in contracts {
            if let Some(contract) = readable(ctx.contract_object(staged_object(approved)))? {
                asked.lift(&contract);
            }
        }
        let (kept, allowed) = (removed(&[removal]), removed(removals));
        Ok(asked.rules.iter().any(|rule| {
            rule.category != Category::NewRequirement
                && rule
                    .scenario
                    .as_ref()
                    .is_some_and(|id| kept.contains(id) && !allowed.contains(id))
        }))
    }

    fn same_leniency(
        &self,
        ctx: &Context,
        proposal: &Proposal,
        rejected: &Proposal,
        approved: &[&Proposal],
    ) -> Result<bool, ApiError> {
        let Ok(unit) = ctx.unit(&proposal.unit) else {
            return Ok(true);
        };
        let (Some(asked), Some(mut refused)) = (
            Leniency::of(self.contracts(ctx, &unit, proposal)?),
            Leniency::of(self.contracts(ctx, &unit, rejected)?),
        ) else {
            return Ok(true);
        };
        for approved in approved {
            if let Some(contract) = readable(ctx.contract_object(staged_object(approved)))? {
                refused.lift(&contract);
            }
        }
        Ok(asked.repeats(&refused))
    }

    fn same_weakening(
        &self,
        ctx: &Context,
        proposal: &Proposal,
        rejected: &Proposal,
        approved: &[&Proposal],
    ) -> Result<bool, ApiError> {
        let Ok(unit) = ctx.unit(&proposal.unit) else {
            return Ok(true);
        };
        let ((Some(old), Some(new)), (Some(before), Some(refused))) = (
            self.policies(ctx, &unit, proposal)?,
            self.policies(ctx, &unit, rejected)?,
        ) else {
            return Ok(true);
        };
        let weakened = |old: &GatePolicy, new: &GatePolicy| -> BTreeSet<String> {
            let changes = self.policy_changes(&unit, old, new).into_iter();
            changes
                .filter(|change| change.weaker)
                .map(|change| change.setting)
                .collect()
        };
        let mut still_refused = weakened(&before, &refused);
        for approved in approved {
            // A setting is lifted when the approved policy is no stricter than the rejected one.
            if let Some(policy) = readable(ctx.policy_object(staged_object(approved)))? {
                let stricter = weakened(&policy, &refused);
                still_refused.retain(|setting| stricter.contains(setting));
            }
        }
        Ok(!weakened(&old, &new).is_disjoint(&still_refused))
    }
}

/// The inputs that these removals name.
fn removed<'a>(removals: &[&'a Proposal]) -> BTreeSet<&'a String> {
    removals
        .iter()
        .flat_map(|removal| removal.scenario_ids.iter().flatten())
        .collect()
}

/// Whether two replacements have the same candidate or come from the same original.
fn same_original(
    ctx: &Context,
    proposal: &Proposal,
    rejected: &Proposal,
    approved: &[&Proposal],
) -> Result<bool, ApiError> {
    let same_candidate = |other: &&Proposal| other.candidate_digest == rejected.candidate_digest;
    if same_candidate(&proposal) && !approved.iter().any(same_candidate) {
        return Ok(true);
    }
    let revision = |proposal: &Proposal| {
        let set = readable(ctx.baseline_set(staged_object(proposal)))?;
        Ok::<_, ApiError>(set.map(|set| set.revision))
    };
    let (Some(asked), Some(refused)) = (revision(proposal)?, revision(rejected)?) else {
        return Ok(true);
    };
    if asked != refused {
        return Ok(false);
    }
    for approved in approved {
        if revision(approved)?.as_ref() == Some(&refused) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Where a contract compares less, or something else, than the one it replaces.
struct Leniency {
    /// Rules added or changed. What was in force under another id is not among them.
    rules: Vec<Rule>,
    /// Assertions that no rule of the new contract replaces.
    dropped: Vec<Rule>,
    /// Newly relaxed settings, in the order of [`relaxed`].
    settings: [bool; 3],
}

impl Leniency {
    fn of((old, new): (Option<Contract>, Option<Contract>)) -> Option<Self> {
        let (mut old, mut new) = (old?, new?);
        let (before, after) = (relaxed(old.compare), relaxed(new.compare));
        let asserts = |rule: &Rule| {
            matches!(
                rule.category,
                Category::MustChange | Category::NewRequirement
            )
        };
        let mut dropped = std::mem::take(&mut old.rules);
        let mut rules = std::mem::take(&mut new.rules);
        rules.retain(|rule| {
            let kept = dropped.iter().position(|old| same_rule(old, rule));
            kept.map(|index| dropped.swap_remove(index)).is_none()
        });
        dropped.retain(|old| asserts(old) && !rules.iter().any(|new| overlap(old, new)));
        Some(Self {
            rules,
            dropped,
            settings: std::array::from_fn(|index| after[index] && !before[index]),
        })
    }

    /// Forget what the user has approved with `contract`.
    fn lift(&mut self, contract: &Contract) {
        self.rules.retain(|refused| {
            !contract.rules.iter().any(|rule| {
                rule.category == refused.category
                    && rule.expected_json == refused.expected_json
                    && (rule.scenario.is_none() || rule.scenario == refused.scenario)
                    && rule.path.covers(&refused.path)
            })
        });
        self.dropped
            .retain(|refused| contract.rules.iter().any(|rule| overlap(rule, refused)));
        for (setting, relaxed) in self.settings.iter_mut().zip(relaxed(contract.compare)) {
            *setting &= !relaxed;
        }
    }

    fn repeats(&self, refused: &Self) -> bool {
        let meet = |asked: &[Rule], refused: &[Rule]| {
            asked
                .iter()
                .any(|rule| refused.iter().any(|other| overlap(rule, other)))
        };
        meet(&self.rules, &refused.rules)
            || meet(&self.dropped, &refused.dropped)
            || (self.settings.iter().zip(refused.settings))
                .any(|(asked, refused)| *asked && refused)
    }
}

/// Whether two rules have a location in common, whatever their categories.
fn overlap(a: &Rule, b: &Rule) -> bool {
    (a.scenario.is_none() || b.scenario.is_none() || a.scenario == b.scenario)
        && (a.path.covers(&b.path) || b.path.covers(&a.path))
}
