//! What the last final check saw of the differences that a contract proposal would accept, for the
//! person who decides it.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::{
    api::{AgentKernelApi as _, ApiError, ProposalRequest, UnitRequest},
    compare::{Diff, DiffKind},
    contract::{Category, Path, Rule},
    state::Action,
};

use crate::{
    Runtime,
    final_report::{DiffExample, plain_diff_kind, plain_location, preview_value},
    inputs::InputBody,
};

/// How the differences relate to the present state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeenBy {
    /// No final check has run, so nothing is known.
    NoCheck,
    /// The latest check, and nothing changed since.
    CurrentCheck,
    /// A check from before the last change.
    OlderCheck,
    /// The latest check; only a build could tell whether the new program changed since.
    MaybeOlderCheck,
}

/// What the latest final check saw of the differences that one proposal would accept.
#[derive(Debug, Clone)]
pub struct CoveredDifferences {
    /// Which check saw them.
    pub seen_by: SeenBy,
    /// Whether no input may be shown now, because the hidden part is not drawn yet.
    pub withheld: bool,
    /// One entry for each rule that the proposal adds or changes, in the order of the contract.
    pub rules: Vec<CoveredByRule>,
    /// The compare settings that it relaxes, in plain words. The check compared them strictly, so
    /// no example can be shown for each input unless the report has one.
    pub relaxed: Vec<RelaxedSetting>,
}

/// What one rule covers.
#[derive(Debug, Clone)]
pub struct CoveredByRule {
    /// The id of the rule.
    pub rule: String,
    /// The place it selects, in plain words.
    pub location: String,
    /// On how many inputs the check saw a difference there. Only inputs that an agent may see now.
    pub inputs: u64,
    /// One of them.
    pub example: Option<CoveredExample>,
}

/// A compare setting that a proposal relaxes.
#[derive(Debug, Clone)]
pub struct RelaxedSetting {
    /// What would no longer be compared, in plain words.
    pub setting: String,
    /// A difference of this kind, when the report has one.
    pub example: Option<CoveredExample>,
}

/// One difference that the check saw.
#[derive(Debug, Clone)]
pub struct CoveredExample {
    /// The input. Never a hidden or an unused sealed one.
    pub input: InputBody,
    /// The old and the new output.
    pub difference: DiffExample,
    /// Whether the old side is what an approved rule requires, not what the original answered.
    pub required: bool,
}

impl Runtime {
    /// What the latest trusted final check saw of the differences that `proposal` would accept;
    /// `None` when it is not a waiting contract proposal. Reads the signed report only and runs
    /// nothing.
    pub fn covered_differences(
        &mut self,
        proposal: &str,
    ) -> Result<Option<CoveredDifferences>, ApiError> {
        let request = ProposalRequest {
            proposal: proposal.to_owned(),
        };
        let reviewed = self.api().proposal(request)?.proposal;
        if reviewed.action != Action::SetContract {
            return Ok(None);
        }
        let unit = reviewed.unit;
        let pending = self.kernel.pending_contract_proposals(&unit)?;
        let Some((_, new)) = pending.into_iter().find(|(entry, _)| entry.id == proposal) else {
            return Ok(None);
        };
        let old = self.kernel.active_contract(&unit)?;
        let rules: Vec<&Rule> = new
            .rules
            .iter()
            .filter(|rule| !old.rules.iter().any(|old| same_rule(old, rule)))
            .collect();
        let relaxed: Vec<Setting> = [
            (
                old.compare.key_order,
                new.compare.key_order,
                Setting::KeyOrder,
            ),
            (
                old.compare.messages,
                new.compare.messages,
                Setting::Messages,
            ),
            (
                old.compare.error_native,
                new.compare.error_native,
                Setting::ErrorNative,
            ),
        ]
        .into_iter()
        .filter_map(|(was, is, setting)| (was && !is).then_some(setting))
        .collect();

        let request = UnitRequest { unit: unit.clone() };
        let gate = self.kernel.latest_gate(request.clone())?;
        let seen_by = match &gate {
            None => SeenBy::NoCheck,
            Some(gate) if !gate.stale_reasons.is_empty() => SeenBy::OlderCheck,
            Some(gate) if gate.target_unknown => SeenBy::MaybeOlderCheck,
            Some(_) => SeenBy::CurrentCheck,
        };
        // Only what may be shown now: a policy may have hidden inputs since the check.
        let visible = self.kernel.agent_inputs(request)?;
        let inputs: BTreeMap<&str, _> = visible
            .scenarios
            .iter()
            .map(|scenario| (scenario.scenario_id.as_str(), scenario))
            .collect();
        let mut seen = Vec::new();
        if let Some(gate) = &gate {
            let reports = [&gate.response.comparison, &gate.response.sealed_comparison];
            for point in reports
                .into_iter()
                .flatten()
                .flat_map(|report| &report.points)
            {
                let Some(&scenario) = inputs.get(point.scenario_id.as_str()) else {
                    continue;
                };
                for outcome in &point.outcomes {
                    let required = matches!(
                        outcome.category,
                        Category::MustChange | Category::NewRequirement
                    );
                    for diff in &outcome.differences {
                        seen.push((scenario, diff, required));
                    }
                }
            }
        }
        let example = |(scenario, diff, required): &(&_, &Diff, bool)| CoveredExample {
            input: InputBody::of(scenario),
            difference: DiffExample {
                location: plain_location(&diff.path),
                path: diff.path.clone(),
                kind: plain_diff_kind(diff.kind).to_owned(),
                expected: diff.expected.as_deref().map(preview_value),
                actual: diff.actual.as_deref().map(preview_value),
            },
            required: *required,
        };

        let rules = rules
            .into_iter()
            .map(|rule| {
                let mut covered = BTreeSet::new();
                let mut first = None;
                for entry in &seen {
                    let (scenario, diff, _) = entry;
                    let id = scenario.scenario_id.as_str();
                    if Path::parse(&diff.path).is_ok_and(|path| rule.covers(id, &path)) {
                        covered.insert(id);
                        first.get_or_insert(entry);
                    }
                }
                CoveredByRule {
                    rule: rule.id.clone(),
                    location: plain_location(&rule.path.render()),
                    inputs: covered.len() as u64,
                    example: first.map(example),
                }
            })
            .collect();
        let relaxed = relaxed
            .into_iter()
            .map(|setting| RelaxedSetting {
                setting: setting.words().to_owned(),
                example: seen
                    .iter()
                    .find(|(_, diff, _)| setting.hides(diff))
                    .map(example),
            })
            .collect();
        Ok(Some(CoveredDifferences {
            seen_by,
            withheld: visible.undrawn,
            rules,
            relaxed,
        }))
    }
}

fn same_rule(a: &Rule, b: &Rule) -> bool {
    a.id == b.id
        && a.category == b.category
        && a.scenario == b.scenario
        && a.path == b.path
        && a.expected_json == b.expected_json
}

/// A compare setting that a contract can relax.
#[derive(Clone, Copy)]
enum Setting {
    KeyOrder,
    Messages,
    ErrorNative,
}

impl Setting {
    const fn words(self) -> &'static str {
        match self {
            Self::KeyOrder => "the order of map keys",
            Self::Messages => "error messages",
            Self::ErrorNative => "native error names",
        }
    }

    /// Whether `diff` is certainly one that this setting would hide. A changed key order cannot
    /// be told from a changed value.
    fn hides(self, diff: &Diff) -> bool {
        match self {
            Self::KeyOrder => false,
            Self::Messages => diff.kind == DiffKind::Message,
            Self::ErrorNative => {
                diff.kind == DiffKind::ErrorKind && diff.path.ends_with(".result.error.native")
            }
        }
    }
}
