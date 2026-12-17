//! Proposal review: builds the contract, policy and re-record reviews a user decides on.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::ApiError;
use ata_types::baseline::BaselineSet;
use ata_types::contract::{Category, Rule, Segment};
use ata_types::json::canonical_json;
use ata_types::policy::{CheckPolicy, CheckScenarios, GateEnvironment};
use ata_types::state::Proposal;

use crate::context::Context;
use crate::{Kernel, invalid};

impl Kernel {
    pub(super) fn contract_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let candidate = ctx.contract_object(proposal.artifact())?;
        let prior = match proposal.prior_contract_digest.clone().flatten() {
            Some(digest) => Some(ctx.contract_object(&digest)?),
            None => None,
        };
        let mut review = vec![
            format!("unit: {}", proposal.unit),
            format!(
                "old contract: {}",
                proposal
                    .prior_contract_digest
                    .clone()
                    .flatten()
                    .unwrap_or_else(|| "none (initial adoption)".into())
            ),
            format!("new contract: {}", proposal.artifact()),
            format!("proposal: {}", proposal.digest()),
        ];
        let settings = candidate.compare;
        let old = prior.as_ref().map_or_else(
            || {
                ctx.unit(&proposal.unit)
                    .ok()
                    .and_then(|u| self.target.default_compare(&u.source))
                    .unwrap_or_default()
            },
            |p| p.compare,
        );
        review.push(format!(
            "compare settings: key_order {} -> {}, messages {} -> {}, error_native {} -> {}",
            old.key_order,
            settings.key_order,
            old.messages,
            settings.messages,
            old.error_native,
            settings.error_native
        ));
        if old.key_order && !settings.key_order {
            review.push("relaxed: map key order is no longer compared".into());
        }
        if old.messages && !settings.messages {
            review.push("relaxed: error messages are no longer compared".into());
        }
        if old.error_native && !settings.error_native {
            review.push("relaxed: native error names are no longer compared".into());
        }
        let before: BTreeMap<&str, &Rule> = prior
            .iter()
            .flat_map(|p| p.rules.iter().map(|r| (r.id.as_str(), r)))
            .collect();
        let describe = |rule: &Rule| {
            format!(
                "{} {}{}{}",
                rule.category.as_str(),
                rule.path.render(),
                rule.scenario.as_ref().map_or_else(
                    || " (every scenario declaring this point)".into(),
                    |s| format!(" in {s}")
                ),
                rule.expected_json
                    .as_ref()
                    .map_or_else(String::new, |e| format!(
                        " expecting {}",
                        canonical_json(e).expect("expectations are canonicalizable")
                    ))
            )
        };
        for rule in &candidate.rules {
            let change = match before.get(rule.id.as_str()) {
                None => "added",
                Some(old)
                    if old.path == rule.path
                        && old.scenario == rule.scenario
                        && old.category == rule.category
                        && old.expected_json == rule.expected_json =>
                {
                    continue;
                }
                Some(_) => "changed",
            };
            match before.get(rule.id.as_str()) {
                Some(old) => {
                    review.push(format!("changed rule {:?}:", rule.id));
                    review.push(format!("  old: {}", describe(old)));
                    review.push(format!("  new: {}", describe(rule)));
                    if old.category == Category::MustChange
                        && matches!(rule.category, Category::Excluded | Category::MayDiffer)
                    {
                        review.push(format!(
                            "weakened: rule {:?} turns an assertion into {}",
                            rule.id,
                            if rule.category == Category::Excluded {
                                "an exclusion"
                            } else {
                                "a permission"
                            }
                        ));
                    }
                    if old.category == Category::NewRequirement
                        && rule.category == Category::Excluded
                    {
                        review.push(format!(
                            "weakened: rule {:?} turns a requirement into an exclusion",
                            rule.id
                        ));
                    }
                    if rule.path.covers(&old.path) && rule.path != old.path {
                        review.push(format!(
                            "widened: rule {:?} now selects an ancestor",
                            rule.id
                        ));
                    }
                    if old.scenario.is_some() && rule.scenario.is_none() {
                        review.push(format!(
                            "widened: rule {:?} no longer names one scenario",
                            rule.id
                        ));
                    }
                }
                None => review.push(format!("{change} rule {:?}: {}", rule.id, describe(rule))),
            }
            if matches!(rule.category, Category::Excluded | Category::MayDiffer) {
                let is_exclusion = rule.category == Category::Excluded;
                if is_exclusion {
                    review.push(format!(
                        "warning: rule {:?} also exempts its selected locations from baseline reproduction",
                        rule.id
                    ));
                }
                match rule.path.segments.as_slice() {
                    [] => review.push(format!(
                        "warning: rule {:?} excludes a whole point",
                        rule.id
                    )),
                    [Segment::Component(_)]
                    | [Segment::Component(_), Segment::Ok | Segment::Error] => {
                        review.push(format!(
                            "warning: rule {:?} {} a whole component or result branch",
                            rule.id,
                            if is_exclusion {
                                "excludes"
                            } else {
                                "permits differences across"
                            }
                        ))
                    }
                    _ => {}
                }
                if rule.scenario.is_none() {
                    review.push(format!(
                        "warning: rule {:?} {} every scenario at point {:?}",
                        rule.id,
                        if is_exclusion {
                            "covers"
                        } else {
                            "permits differences across"
                        },
                        rule.path.point
                    ));
                }
            }
        }
        for (id, old) in before
            .iter()
            .filter(|(id, _)| !candidate.rules.iter().any(|r| r.id == **id))
        {
            review.push(format!(
                "removed rule {id:?}: {}{}",
                describe(old),
                match old.category {
                    Category::MustChange =>
                        " (weakened: the assertion is removed and the point returns to preserve)",
                    Category::NewRequirement => " (weakened: the requirement is removed)",
                    _ => "",
                }
            ));
        }
        if !candidate.scenarios.is_empty() {
            review.push(format!(
                "baseline-free scenarios: {}",
                candidate.scenarios.len()
            ));
        }
        if prior.is_none() {
            review.push(format!("full document: {}", candidate.to_canonical()));
        }
        Ok(review)
    }

    pub(super) fn policy_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let candidate = ctx.policy_object(proposal.artifact())?;
        let prior = match proposal.prior_policy_digest.clone().flatten() {
            Some(digest) => Some(ctx.policy_object(&digest)?),
            None => None,
        };
        let mut review = vec![
            format!("unit: {}", proposal.unit),
            format!(
                "old policy: {}",
                proposal
                    .prior_policy_digest
                    .clone()
                    .flatten()
                    .unwrap_or_else(|| "none (initial adoption)".into())
            ),
            format!("new policy: {}", proposal.artifact()),
            format!("proposal: {}", proposal.digest()),
        ];
        let old_hidden = prior.as_ref().map_or(0, |p| p.hidden_count);
        review.push(format!(
            "hidden_count: {} -> {}",
            old_hidden, candidate.hidden_count
        ));
        if candidate.hidden_count < old_hidden {
            review.push(format!(
                "weakened: hidden count reduced from {} to {}",
                old_hidden, candidate.hidden_count
            ));
        }
        let old_sealed = prior.as_ref().and_then(|p| p.sealed);
        if old_sealed != candidate.sealed {
            let fmt_sealed = |s: Option<ata_types::policy::SealedPolicy>| match s {
                None => "default (up to 10 when available)".to_owned(),
                Some(p) => format!("batch_size {}", p.batch_size),
            };
            review.push(format!(
                "sealed: {} -> {}",
                fmt_sealed(old_sealed),
                fmt_sealed(candidate.sealed)
            ));
            match (old_sealed, candidate.sealed) {
                (Some(old), Some(new)) if new.batch_size < old.batch_size => {
                    review.push(format!(
                        "weakened: sealed batch_size reduced from {} to {}",
                        old.batch_size, new.batch_size
                    ));
                }
                (None, Some(new)) if new.batch_size == 0 => {
                    review.push("weakened: sealed scenario draw disabled (batch_size 0)".into());
                }
                _ => {}
            }
        }
        let old_env = prior.as_ref().and_then(|p| p.environment);
        if old_env != candidate.environment {
            let fmt_env = |e: Option<GateEnvironment>| match e {
                None => "default (local)".to_owned(),
                Some(env) => env.as_str().to_owned(),
            };
            review.push(format!(
                "environment: {} -> {}",
                fmt_env(old_env),
                fmt_env(candidate.environment)
            ));
            if old_env == Some(GateEnvironment::Separate)
                && candidate.environment != Some(GateEnvironment::Separate)
            {
                review.push(format!(
                    "weakened: gate environment relaxed from separate to {}",
                    fmt_env(candidate.environment)
                ));
            }
        }
        let old_ignore: BTreeSet<&str> = prior
            .as_ref()
            .and_then(|p| p.copy_scan.as_ref())
            .into_iter()
            .flat_map(|c| c.ignore.iter().map(String::as_str))
            .collect();
        let new_ignore: BTreeSet<&str> = candidate
            .copy_scan
            .as_ref()
            .into_iter()
            .flat_map(|c| c.ignore.iter().map(String::as_str))
            .collect();
        if old_ignore != new_ignore {
            let fmt_ignore = |set: &BTreeSet<&str>| {
                if set.is_empty() {
                    "none".to_owned()
                } else {
                    set.iter().copied().collect::<Vec<_>>().join(", ")
                }
            };
            review.push(format!(
                "copy_scan.ignore: [{}] -> [{}]",
                fmt_ignore(&old_ignore),
                fmt_ignore(&new_ignore)
            ));
            for added in new_ignore.difference(&old_ignore) {
                review.push(format!("weakened: copy_scan.ignore added {added:?}"));
            }
        }
        let describe = |check: &CheckPolicy| {
            let scenarios = match &check.scenarios {
                CheckScenarios::Selection => "selection".to_owned(),
                CheckScenarios::Explicit(ids) => format!("{} explicit scenario(s)", ids.len()),
            };
            let bound = if check.bound.is_empty() {
                "none".to_owned()
            } else {
                check.bound.join(", ")
            };
            format!(
                "kind {} checker {:?} at {} scenarios {} bound [{}]",
                check.kind, check.checker.name, check.checker.digest, scenarios, bound
            )
        };
        let before: BTreeMap<&str, &CheckPolicy> = prior
            .iter()
            .flat_map(|p| p.checks.iter().map(|(k, v)| (k.as_str(), v)))
            .collect();
        for (name, check) in &candidate.checks {
            match before.get(name.as_str()) {
                None => review.push(format!("added check {name:?}: {}", describe(check))),
                Some(old) if *old == check => continue,
                Some(old) => {
                    review.push(format!("changed check {name:?}:"));
                    review.push(format!("  old: {}", describe(old)));
                    review.push(format!("  new: {}", describe(check)));
                    for key in &old.bound {
                        if !check.bound.contains(key) {
                            review.push(format!(
                                "weakened: check {name:?} dropped bound key {key:?}"
                            ));
                        }
                    }
                    match (&old.scenarios, &check.scenarios) {
                        (CheckScenarios::Selection, CheckScenarios::Explicit(_)) => {
                            review.push(format!(
                                "weakened: check {name:?} narrowed scenarios from selection to explicit list"
                            ));
                        }
                        (CheckScenarios::Explicit(old_ids), CheckScenarios::Explicit(new_ids))
                            if old_ids.iter().any(|id| !new_ids.contains(id)) =>
                        {
                            review.push(format!(
                                "weakened: check {name:?} narrowed explicit scenario list"
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        for (name, old) in before
            .iter()
            .filter(|(name, _)| !candidate.checks.contains_key(**name))
        {
            review.push(format!("removed check {name:?}: {}", describe(old)));
            review.push(format!("weakened: required check {name:?} removed"));
        }
        if prior.is_none() {
            review.push(format!("full document: {}", candidate.to_canonical()));
        }
        Ok(review)
    }

    pub(super) fn rerecord_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let mut review = Vec::new();
        let candidate: BaselineSet = ctx
            .object(proposal.artifact())?
            .parse()
            .map_err(|err| invalid(format!("staged candidate: {err}")))?;
        review.push(format!(
            "candidate {}: {} scenarios, {} points, original revision {}",
            proposal.artifact(),
            candidate.scenarios.len(),
            candidate.observations.len(),
            candidate.revision
        ));
        match ctx.ledger.record(&proposal.unit) {
            Some((_, former)) => {
                let former = ctx.baseline_set(former)?;
                let old: BTreeMap<_, _> = former
                    .observations
                    .iter()
                    .map(|o| {
                        (
                            (o.scenario_id.clone(), o.point.clone()),
                            o.observation.to_json(),
                        )
                    })
                    .collect();
                let changed = candidate
                    .observations
                    .iter()
                    .filter(|o| {
                        old.get(&(o.scenario_id.clone(), o.point.clone()))
                            != Some(&o.observation.to_json())
                    })
                    .count();
                review.push(format!(
                    "former baseline {}: {} points; {changed} candidate points differ or are new",
                    former.digest(),
                    former.observations.len()
                ));
            }
            None if ctx.ledger.untrusted_record(&proposal.unit) => review.push(
                "former baseline: present only in unauthenticated history (not trusted)".into(),
            ),
            None => review.push("former baseline: unavailable".into()),
        }
        Ok(review)
    }
}
