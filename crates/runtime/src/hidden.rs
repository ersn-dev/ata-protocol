//! `ata --show-hidden`: the hidden inputs of the latest final check and their results, for a person
//! only. It runs nothing.

use std::{collections::BTreeSet, path::PathBuf};

use ata_kernel::HiddenFound;
use ata_types::{
    api::{ApiError, StatusRequest, UnitRequest},
    compare::{CompareReport, Diff, Status},
    scenario::Scenario,
};

use crate::{
    RuntimeConfig,
    diff::invalid,
    final_report::{DiffExample, plain_diff_kind, plain_location, preview_value},
    inputs::InputBody,
    open,
};

/// The hidden part of one unit's latest final check.
#[derive(Debug, Clone)]
pub struct HiddenUnit {
    /// Unit id.
    pub unit: String,
    /// Why the check says nothing about the present state.
    pub stale_reasons: Vec<String>,
    /// Whether only a build could tell if the new program changed since.
    pub target_unknown: bool,
    /// What there is to show.
    pub results: HiddenResults,
}

/// Whether hidden results can be shown.
#[derive(Debug, Clone)]
pub enum HiddenResults {
    /// No final check ran.
    NoCheck,
    /// The check hid no input.
    NothingHidden,
    /// The results were kept on another machine.
    NotOnThisMachine,
    /// The hidden inputs.
    Shown {
        /// When the check ended.
        at: String,
        /// Whether the whole check passed.
        passed: bool,
        /// Whether the check got as far as running them.
        ran: bool,
        /// The inputs in recording order. Never an unused sealed input.
        inputs: Vec<HiddenInput>,
    },
}

/// One hidden input and what came out.
#[derive(Debug, Clone)]
pub struct HiddenInput {
    /// The full scenario id.
    pub scenario_id: String,
    /// What the programs were given.
    pub input: InputBody,
    /// Where the two programs differ and no rule accepts it.
    pub differences: Vec<DiffExample>,
    /// Where they differ and a rule accepts it.
    pub accepted: Vec<DiffExample>,
    /// Why there is no result, or only a part of one.
    pub incomplete: Vec<String>,
}

/// The hidden part of the latest final check of `unit`, or of every supported unit, on the user's
/// channel. The caller has made sure that a person reads it in a terminal.
pub fn show_hidden(
    project: PathBuf,
    unit: Option<String>,
    config: RuntimeConfig,
) -> Result<Vec<HiddenUnit>, ApiError> {
    let mut runtime = open(project, config)?;
    let is_named = unit.is_some();
    let units = runtime.kernel.units_at_rest(StatusRequest { unit })?;
    let mut shown = Vec::with_capacity(units.len());
    for at_rest in units {
        if let Some(reason) = at_rest.unsupported {
            if is_named {
                return Err(invalid(reason));
            }
            continue;
        }
        let view = runtime
            .kernel
            .hidden_view(UnitRequest { unit: at_rest.unit })?;
        let results = match view.found {
            HiddenFound::NoGate => HiddenResults::NoCheck,
            HiddenFound::NothingHidden => HiddenResults::NothingHidden,
            HiddenFound::NotHere => HiddenResults::NotOnThisMachine,
            HiddenFound::Part(part) => HiddenResults::Shown {
                at: part.at,
                passed: part.passed,
                ran: part.report.is_some(),
                inputs: part
                    .scenarios
                    .iter()
                    .map(|scenario| hidden_input(scenario, part.report.as_ref()))
                    .collect(),
            },
        };
        shown.push(HiddenUnit {
            unit: view.unit,
            stale_reasons: view.stale_reasons,
            target_unknown: view.target_unknown,
            results,
        });
    }
    if shown.is_empty() {
        return Err(invalid(
            "no supported discovered units; run `ata start` first",
        ));
    }
    Ok(shown)
}

/// One hidden input with what `report` says about it.
fn hidden_input(scenario: &Scenario, report: Option<&CompareReport>) -> HiddenInput {
    let id = &scenario.scenario_id;
    let mut input = HiddenInput {
        scenario_id: id.clone(),
        input: InputBody::of(scenario),
        differences: Vec::new(),
        accepted: Vec::new(),
        incomplete: Vec::new(),
    };
    let Some(report) = report else { return input };
    let mut incomplete = BTreeSet::new();
    for (_, reason) in report.failures.iter().filter(|(failed, _)| failed == id) {
        incomplete.insert(format!("the run failed: {reason}"));
    }
    for unexpected in report.unexpected.iter().filter(|u| &u.scenario_id == id) {
        let kind = unexpected.kind.as_str();
        incomplete.insert(format!("unexpected {kind} observation"));
    }
    for point in report.points.iter().filter(|p| &p.scenario_id == id) {
        for outcome in &point.outcomes {
            let examples = outcome.differences.iter().map(example);
            match outcome.status {
                Status::Missing => {
                    incomplete.insert("a result is missing".to_owned());
                }
                Status::NotRun => {
                    incomplete.insert("not run".to_owned());
                }
                Status::Mismatch if outcome.differences.is_empty() => {
                    let path = outcome.path.clone().unwrap_or_else(|| point.point.clone());
                    input.differences.push(DiffExample {
                        location: plain_location(&path),
                        path,
                        kind: "mismatch".to_owned(),
                        expected: None,
                        actual: None,
                    });
                }
                Status::Mismatch => input.differences.extend(examples),
                _ => input.accepted.extend(examples),
            }
        }
    }
    input.incomplete = incomplete.into_iter().collect();
    input
}

fn example(diff: &Diff) -> DiffExample {
    DiffExample {
        location: plain_location(&diff.path),
        path: diff.path.clone(),
        kind: plain_diff_kind(diff.kind).to_owned(),
        expected: diff.expected.as_deref().map(preview_value),
        actual: diff.actual.as_deref().map(preview_value),
    }
}
