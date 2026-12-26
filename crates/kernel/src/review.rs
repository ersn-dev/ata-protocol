//! Proposal review: builds the contract, policy, replacement and removal reviews a user
//! decides on.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::ApiError;
use ata_types::baseline::BaselineSet;
use ata_types::contract::{Category, Rule, Segment};
use ata_types::json::{canonical_json, serde_json::Value as Json};
use ata_types::policy::{CheckPolicy, CheckScenarios, GateEnvironment, GatePolicy};
use ata_types::state::Proposal;

use crate::Kernel;
use crate::context::{Context, readable};
use crate::decisions::{UNKNOWN_DEFAULT_CHECKS, check_changes};
use crate::ledger::staged_object;

/// The review of a proposal whose stored document is missing or damaged.
pub(super) fn lost_review(proposal: &Proposal) -> Vec<String> {
    vec![
        format!("unit: {}", proposal.unit),
        format!("proposal: {}", proposal.digest()),
        "warning: the stored document of this proposal is missing or damaged, so what it changes is unknown; until it is restored in `.ata/objects/`, the proposal can only be rejected".into(),
    ]
}

/// The end of a review when the document that the proposal replaces cannot be read.
fn unknown_prior(kind: &str, candidate: &str) -> [String; 2] {
    [
        format!(
            "warning: the {kind} that this one replaces cannot be read, so what changes is unknown"
        ),
        format!("full document: {candidate}"),
    ]
}

impl Kernel {
    pub(super) fn contract_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let candidate = ctx.contract_object(staged_object(proposal))?;
        let prior_digest = proposal
            .prior_contract_digest
            .as_ref()
            .and_then(Option::as_ref);
        let prior = match prior_digest {
            Some(digest) => readable(ctx.contract_object(digest))?,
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
            format!("new contract: {}", staged_object(proposal)),
            format!("proposal: {}", proposal.digest()),
        ];
        if prior.is_none() && prior_digest.is_some() {
            review.extend(unknown_prior("contract", candidate.to_canonical()));
            review.extend(self.accepted_without_user(ctx, proposal)?);
            return Ok(review);
        }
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
        review.extend(self.accepted_without_user(ctx, proposal)?);
        Ok(review)
    }

    pub(super) fn policy_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let candidate = ctx.policy_object(staged_object(proposal))?;
        let prior_digest = proposal
            .prior_policy_digest
            .as_ref()
            .and_then(Option::as_ref);
        let prior = match prior_digest {
            Some(digest) => readable(ctx.policy_object(digest))?,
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
            format!("new policy: {}", staged_object(proposal)),
            format!("proposal: {}", proposal.digest()),
        ];
        if prior.is_none() && prior_digest.is_some() {
            review.extend(unknown_prior("policy", candidate.to_canonical()));
            review.extend(self.accepted_without_user(ctx, proposal)?);
            return Ok(review);
        }
        let tool = ctx
            .unit(&proposal.unit)
            .ok()
            .and_then(|unit| self.target.default_policy(&unit.source))
            .unwrap_or_default();
        let old_hidden = prior
            .as_ref()
            .map_or(tool.hidden_count.unwrap_or(0), |p| p.hidden_count);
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
            let default_drawn = tool
                .sealed
                .and_then(|sealed| sealed.batch_size)
                .unwrap_or(10);
            let fmt_sealed = |s: Option<ata_types::policy::SealedPolicy>| match s {
                None => format!("default (up to {default_drawn} when available)"),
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
                (Some(old), None) if old.batch_size > 0 => {
                    review.push(format!(
                        "weakened: sealed batch_size requirement ({}) dropped to best-effort default (up to {default_drawn})",
                        old.batch_size
                    ));
                }
                (None, Some(new)) if new.batch_size == 0 => {
                    review.push("weakened: sealed scenario draw disabled (batch_size 0)".into());
                }
                (None, Some(new)) if new.batch_size < default_drawn => {
                    review.push(format!(
                        "weakened: sealed batch_size reduced from default (up to {default_drawn}) to {}",
                        new.batch_size
                    ));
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
        let old_ignore: BTreeSet<&str> = match prior.as_ref().and_then(|p| p.copy_scan.as_ref()) {
            Some(scan) => scan.ignore.iter().map(String::as_str).collect(),
            None => tool.copy_scan_ignore().iter().map(String::as_str).collect(),
        };
        let new_ignore: BTreeSet<&str> = match candidate.copy_scan.as_ref() {
            Some(scan) => scan.ignore.iter().map(String::as_str).collect(),
            None => tool.copy_scan_ignore().iter().map(String::as_str).collect(),
        };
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
        let implicit = GatePolicy::implicit(&proposal.unit);
        let tool_checkers = self.target.default_checkers();
        let changes = check_changes(
            tool_checkers.as_deref().unwrap_or_default(),
            prior.as_ref().unwrap_or(&implicit),
            &candidate,
        );
        if tool_checkers.is_err() && !changes.is_empty() {
            review.push(format!("warning: {UNKNOWN_DEFAULT_CHECKS}"));
        }
        for change in &changes {
            let name = &change.name;
            if change.strict_only {
                review.push(change.line());
                continue;
            }
            match (&change.old, &change.new) {
                (None, None) => {}
                (None, Some(check)) => {
                    review.push(format!("added check {name:?}: {}", describe(check)));
                }
                (Some(old), None) => {
                    review.push(format!("removed check {name:?}: {}", describe(old)));
                    if change.weaker {
                        review.push(format!("weakened: required check {name:?} removed"));
                    }
                }
                (Some(old), Some(check)) => {
                    review.push(format!("changed check {name:?}:"));
                    review.push(format!("  old: {}", describe(old)));
                    review.push(format!("  new: {}", describe(check)));
                    if old.kind != check.kind || old.checker != check.checker {
                        review.push(format!(
                            "weakened: check {name:?} now has another kind or checker"
                        ));
                    }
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
        if prior.is_none() {
            review.push(format!("full document: {}", candidate.to_canonical()));
        }
        review.extend(self.accepted_without_user(ctx, proposal)?);
        Ok(review)
    }

    pub(super) fn rerecord_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let candidate = ctx.baseline_set(staged_object(proposal))?;
        let mut review = vec![
            format!("reason: {}", proposal.reason),
            format!(
                "candidate {}: {} scenarios, {} points, original revision {}",
                staged_object(proposal),
                candidate.scenarios.len(),
                candidate.observations.len(),
                candidate.revision
            ),
        ];
        let damaged = ctx.damaged_baseline(&proposal.unit)?;
        let (former, inputs, revealed) = if let Some(remains) = damaged {
            review.push(format!(
                "former baseline {}: unavailable, because part of it is missing or damaged",
                remains.digest
            ));
            if !remains.inputs_complete {
                review.push(
                    "lost: recorded inputs that cannot be listed; any that this candidate lacks would no longer be compared. Restore `.ata/objects/` from a backup, or check the candidate's inputs, before approving"
                        .into(),
                );
            }
            if ctx
                .ledger
                .gate(&proposal.unit)
                .is_some_and(|(_, gate)| !gate.passed)
            {
                review.push("the unit's last gate failed".into());
            }
            if let Some(former) = remains.set.as_ref().or(remains.root_set.as_ref()) {
                review.push(format!("former original revision: {}", former.revision));
            }
            if remains.lost_batches > 0 {
                review.push(format!(
                    "lost: the inputs of {} batches revealed by a gate, which cannot be read",
                    remains.lost_batches
                ));
            }
            (remains.set, remains.inputs, remains.revealed)
        } else if let Some(active) = ctx.active_baseline(&proposal.unit)? {
            review.push(format!(
                "former baseline {}: {} scenarios, {} points, original revision {}",
                active.digest,
                active.set.scenarios.len(),
                active.set.observations.len(),
                active.set.revision
            ));
            let inputs = scenario_ids(&active.set);
            (Some(active.set), inputs, active.revealed)
        } else {
            for id in ctx.untrusted_removals(&proposal.unit) {
                if !candidate.scenarios.iter().any(|s| s.scenario_id == *id) {
                    review.push(format!(
                        "lost: input {id}, removed in unauthenticated history (not trusted), would not be compared"
                    ));
                }
            }
            let Some(address) = ctx.ledger.untrusted_record(&proposal.unit) else {
                review.push("former baseline: unavailable".into());
                return Ok(review);
            };
            let Ok(former) = ctx.baseline_set(address) else {
                review.push(
                    "former baseline: present only in unauthenticated history, and unavailable"
                        .into(),
                );
                return Ok(review);
            };
            review.push(format!(
                "former baseline {address}: present only in unauthenticated history (not trusted); {} scenarios, {} points, original revision {}",
                former.scenarios.len(),
                former.observations.len(),
                former.revision
            ));
            let inputs = scenario_ids(&former);
            (Some(former), inputs, Vec::new())
        };
        let new = results(&candidate);
        let old = former.as_ref().map(results);
        for (key @ (scenario_id, point), result) in &new {
            match old.as_ref().map(|old| old.get(key)) {
                Some(Some(former)) if former == result => {}
                Some(Some(former)) => review.push(format!(
                    "changed result {scenario_id} at {point}: {former} -> {result}"
                )),
                Some(None) => {
                    review.push(format!("new input {scenario_id} at {point}: {result}"));
                }
                None => review.push(format!("result {scenario_id} at {point}: {result}")),
            }
        }
        let kept: BTreeSet<&str> = new.keys().map(|(id, _)| *id).collect();
        for id in &inputs {
            if !kept.contains(id.as_str()) {
                review.push(format!("lost: input {id} would no longer be compared"));
            }
        }
        for entry in &revealed {
            if !kept.contains(entry.scenario.scenario_id.as_str()) {
                review.push(format!(
                    "lost: input {}, revealed by a gate, would no longer be compared",
                    entry.scenario.scenario_id
                ));
            }
        }
        Ok(review)
    }

    pub(super) fn removal_review(
        &self,
        ctx: &Context,
        proposal: &Proposal,
    ) -> Result<Vec<String>, ApiError> {
        let mut review = vec![
            format!("unit: {}", proposal.unit),
            format!("proposal: {}", proposal.digest()),
            format!("reason: {}", proposal.reason),
        ];
        let Some(active) = readable(ctx.active_baseline(&proposal.unit))? else {
            review.push(
                "warning: the recorded baseline cannot be read, because part of it is missing or damaged, so the inputs cannot be shown"
                    .into(),
            );
            let ids = proposal.scenario_ids.iter().flatten();
            review.extend(ids.map(|id| format!("removes input {id}")));
            return Ok(review);
        };
        let recorded = active.as_ref().map(|active| results(&active.set));
        let (contract, _, _) = ctx.active_contract(&proposal.unit, None, Vec::new())?;
        for id in proposal.scenario_ids.iter().flatten() {
            let scenario = active
                .iter()
                .flat_map(|active| &active.set.scenarios)
                .find(|scenario| scenario.scenario_id == *id);
            let Some(scenario) = scenario else {
                review.push(format!("input {id}: not in the active baseline"));
                continue;
            };
            review.push(format!("removed input {id}: {}", canonical(&scenario.body)));
            for ((scenario_id, point), result) in recorded.iter().flatten() {
                if scenario_id == id {
                    review.push(format!("  recorded result at {point}: {result}"));
                }
            }
            for rule in &contract.rules {
                if rule.scenario.as_ref() == Some(id) {
                    review.push(format!(
                        "  rule {:?} names this input and would no longer apply",
                        rule.id
                    ));
                }
            }
        }
        Ok(review)
    }
}

fn scenario_ids(set: &BaselineSet) -> Vec<String> {
    set.scenarios
        .iter()
        .map(|scenario| scenario.scenario_id.clone())
        .collect()
}

/// Canonical recorded results by `(scenario_id, point)`.
fn results(set: &BaselineSet) -> BTreeMap<(&str, &str), String> {
    set.observations
        .iter()
        .map(|record| {
            (
                (record.scenario_id.as_str(), record.point.as_str()),
                canonical(&record.observation.to_json()),
            )
        })
        .collect()
}

fn canonical(json: &Json) -> String {
    canonical_json(json).expect("stored evidence is canonicalizable")
}
