//! Comparison plans and contract checks: baseline construction, planned points for
//! baseline/contract/sealed scenarios, and contract validation against a unit.

use std::collections::{BTreeMap, BTreeSet};

use ata_types::api::{ApiError, ErrorCode};
use ata_types::baseline::BaselineSet;
use ata_types::compare::{CompareReport, PlannedPoint};
use ata_types::contract::{Category, Contract, Rule, Segment};
use ata_types::scenario::{PointObservation, Scenario};
use ata_types::sealed::SealedEntry;

use crate::error;

/// Build a baseline set from an original capture stream, requiring non-empty unit,
/// at least one scenario, and one usable observation per declared point.
/// `required_commands` holds the source's prerequisite results the recording ran under.
pub(super) fn build_baseline(
    unit: String,
    source: String,
    revision: String,
    required_commands: BTreeMap<String, String>,
    scenarios: Vec<Scenario>,
    records: Vec<PointObservation>,
) -> Result<BaselineSet, String> {
    if unit.is_empty() {
        return Err("baseline unit must not be empty".into());
    }
    if scenarios.is_empty() {
        return Err("a baseline set needs at least one scenario".into());
    }
    let mut received: BTreeMap<(String, String), PointObservation> = BTreeMap::new();
    for mut record in records {
        record.restore_received().map_err(|err| err.to_string())?;
        let key = (record.scenario_id.clone(), record.point.clone());
        if received.insert(key, record).is_some() {
            return Err("original capture repeats a (scenario, point) record".into());
        }
    }
    let mut observations = Vec::with_capacity(received.len());
    let mut ids = BTreeSet::new();
    for scenario in &scenarios {
        if !ids.insert(scenario.scenario_id.as_str()) {
            return Err(format!("scenario {} is repeated", scenario.scenario_id));
        }
        for decl in scenario.points() {
            let record = received
                .remove(&(scenario.scenario_id.clone(), decl.name.clone()))
                .ok_or_else(|| {
                    format!(
                        "original capture is missing {}:{}",
                        scenario.scenario_id, decl.name
                    )
                })?;
            if !record.observation.has_exactly(&decl.components) {
                return Err(format!(
                    "original capture at {}:{} does not have exactly the declared components",
                    scenario.scenario_id, decl.name
                ));
            }
            observations.push(record);
        }
    }
    if let Some(((id, point), _)) = received.into_iter().next() {
        return Err(format!(
            "original capture has an unexpected record {id}:{point}"
        ));
    }
    Ok(BaselineSet {
        unit,
        source: Some(source),
        revision,
        required_commands,
        scenarios,
        observations,
    })
}

/// `set` with only the scenarios `keep` accepts and their records.
pub(super) fn subset(set: &BaselineSet, keep: impl Fn(&str) -> bool) -> BaselineSet {
    BaselineSet {
        unit: set.unit.clone(),
        source: set.source.clone(),
        revision: set.revision.clone(),
        required_commands: set.required_commands.clone(),
        scenarios: set
            .scenarios
            .iter()
            .filter(|scenario| keep(&scenario.scenario_id))
            .cloned()
            .collect(),
        observations: set
            .observations
            .iter()
            .filter(|record| keep(&record.scenario_id))
            .cloned()
            .collect(),
    }
}

/// `set` without the listed scenarios; `None` when one of them is not in it or none would remain.
pub(super) fn without(set: &BaselineSet, scenario_ids: &[String]) -> Option<BaselineSet> {
    let listed: BTreeSet<&str> = scenario_ids.iter().map(String::as_str).collect();
    let kept = subset(set, |id| !listed.contains(id));
    (!kept.scenarios.is_empty() && kept.scenarios.len() + listed.len() == set.scenarios.len())
        .then_some(kept)
}

/// The comparison plan for one baseline set: every declared point in canonical order.
pub(super) fn baseline_plan(baseline: &BaselineSet) -> Vec<PlannedPoint> {
    let mut components = BTreeMap::new();
    for scenario in &baseline.scenarios {
        for decl in scenario.points() {
            components.insert((scenario.scenario_id.as_str(), decl.name), decl.components);
        }
    }
    baseline
        .observations
        .iter()
        .map(|record| PlannedPoint {
            scenario_id: record.scenario_id.clone(),
            point: record.point.clone(),
            components: components[&(record.scenario_id.as_str(), record.point.clone())].clone(),
            baseline: Some(record.observation.clone()),
        })
        .collect()
}

pub(super) fn combined_scenarios(
    baseline: Option<&BaselineSet>,
    contract: &Contract,
) -> Vec<Scenario> {
    baseline
        .into_iter()
        .flat_map(|b| b.scenarios.iter())
        .chain(contract.scenarios.iter())
        .cloned()
        .collect()
}

fn contract_plan(scenarios: &[Scenario]) -> Vec<PlannedPoint> {
    scenarios
        .iter()
        .flat_map(|scenario| {
            scenario.points().into_iter().map(|decl| PlannedPoint {
                scenario_id: scenario.scenario_id.clone(),
                point: decl.name,
                components: decl.components,
                baseline: None,
            })
        })
        .collect()
}

pub(super) fn combined_plan(
    baseline: Option<&BaselineSet>,
    contract: &Contract,
) -> Vec<PlannedPoint> {
    let mut plan = baseline.map_or_else(Vec::new, baseline_plan);
    plan.extend(contract_plan(&contract.scenarios));
    plan
}

/// Build a comparison plan from sealed entries in entry / point order.
pub(super) fn sealed_entries_plan(entries: &[SealedEntry]) -> Vec<PlannedPoint> {
    let mut plan = Vec::new();
    for entry in entries {
        let mut by_point: BTreeMap<&str, &PointObservation> = BTreeMap::new();
        for obs in &entry.observations {
            by_point.insert(obs.point.as_str(), obs);
        }
        for decl in entry.scenario.points() {
            let baseline = by_point
                .get(decl.name.as_str())
                .map(|obs| obs.observation.clone());
            plan.push(PlannedPoint {
                scenario_id: entry.scenario.scenario_id.clone(),
                point: decl.name,
                components: decl.components,
                baseline,
            });
        }
    }
    plan
}

/// Stamp `baseline_kind` on report points originating from `entries`.
pub(super) fn stamp_baseline_kinds(report: &mut CompareReport, entries: &[SealedEntry]) {
    if entries.is_empty() {
        return;
    }
    let kinds: BTreeMap<&str, &str> = entries
        .iter()
        .map(|entry| {
            (
                entry.scenario.scenario_id.as_str(),
                entry.baseline_kind.as_str(),
            )
        })
        .collect();
    for point in &mut report.points {
        if let Some(&kind) = kinds.get(point.scenario_id.as_str()) {
            point.baseline_kind = Some(kind.to_owned());
        }
    }
}

fn validate_x_scenarios(rules: &[Rule], scenarios: &[Scenario]) -> Result<(), String> {
    for scenario in scenarios {
        let id = scenario.scenario_id.as_str();
        let points = scenario.points();
        let has_requirement = rules.iter().any(|rule| {
            rule.category == Category::NewRequirement && rule.scenario.as_deref() == Some(id)
        });
        if !has_requirement {
            return Err(format!(
                "baseline-free scenario {id} lacks a new-requirement rule"
            ));
        }
        for rule in rules
            .iter()
            .filter(|rule| rule.scenario.as_deref() == Some(id))
        {
            if !points.iter().any(|point| point.name == rule.path.point) {
                return Err(format!(
                    "rule {:?} selects undeclared point {:?} on scenario {id}",
                    rule.id, rule.path.point
                ));
            }
            if !(rule.category == Category::NewRequirement
                || (rule.category == Category::Excluded && rule.path.segments.is_empty()))
            {
                return Err(format!(
                    "rule {:?} ({}) requires a baseline and cannot target baseline-free scenario {id}",
                    rule.id,
                    rule.category.as_str()
                ));
            }
        }
        for point in &points {
            let covered = rules.iter().any(|rule| {
                rule.applies(id, &point.name)
                    && (rule.category == Category::NewRequirement
                        || (rule.category == Category::Excluded && rule.path.segments.is_empty()))
            });
            if !covered {
                return Err(format!(
                    "baseline-free scenario {id} point {:?} requires a new-requirement or root excluded rule",
                    point.name
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_contract_for_unit(
    candidate: &Contract,
    baseline: Option<&BaselineSet>,
) -> Result<(), ApiError> {
    validate_x_scenarios(&candidate.rules, &candidate.scenarios)
        .map_err(|reason| error(ErrorCode::InvalidRequest, reason))?;
    let has_baseline_scenario =
        |id: &str| baseline.is_some_and(|b| b.scenarios.iter().any(|s| s.scenario_id == id));
    for scenario in &candidate.scenarios {
        if has_baseline_scenario(&scenario.scenario_id) {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "new_requirement_scenarios entry {} already has a baseline; use must-change instead",
                    scenario.scenario_id
                ),
            ));
        }
    }
    let x_scenario = |id: &str| candidate.scenarios.iter().find(|s| s.scenario_id == id);
    for rule in &candidate.rules {
        if rule.category == Category::NewRequirement {
            let scenario_id = rule
                .scenario
                .as_deref()
                .expect("new-requirement requires an exact scenario");
            if has_baseline_scenario(scenario_id) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!(
                        "rule {:?}: new-requirement cannot target scenario {scenario_id} which has a baseline; use must-change instead",
                        rule.id
                    ),
                ));
            }
            let Some(scenario) = x_scenario(scenario_id) else {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!(
                        "rule {:?}: new-requirement scenario {scenario_id} must be declared in new_requirement_scenarios",
                        rule.id
                    ),
                ));
            };
            if !scenario.points().iter().any(|p| p.name == rule.path.point) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!(
                        "rule {:?}: scenario {scenario_id} has no point {:?}",
                        rule.id, rule.path.point
                    ),
                ));
            }
            continue;
        }
        let Some(scenario_id) = &rule.scenario else {
            continue;
        };
        if let Some(scenario) = x_scenario(scenario_id) {
            if !(rule.category == Category::Excluded && rule.path.segments.is_empty()) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!(
                        "rule {:?}: {} requires a baseline and cannot target baseline-free scenario {scenario_id}",
                        rule.id,
                        rule.category.as_str()
                    ),
                ));
            }
            if !scenario.points().iter().any(|p| p.name == rule.path.point) {
                return Err(error(
                    ErrorCode::InvalidRequest,
                    format!(
                        "rule {:?}: scenario {scenario_id} has no point {:?}",
                        rule.id, rule.path.point
                    ),
                ));
            }
        }
    }
    check_expectations(candidate, baseline)
}

/// Every exact selector of a proposed contract must name a scenario and point in scope. An
/// approved rule can outlive its scenario and then does not apply, so only a proposal is
/// held to this (verification §3.5).
pub(super) fn validate_selectors(
    candidate: &Contract,
    baseline: Option<&BaselineSet>,
) -> Result<(), ApiError> {
    for rule in &candidate.rules {
        if let Some(scenario_id) = &rule.scenario
            && !candidate
                .scenarios
                .iter()
                .any(|s| s.scenario_id == *scenario_id)
            && !baseline.is_some_and(|b| b.declares(scenario_id, &rule.path.point))
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "rule {:?} selects scenario {scenario_id} at point {:?}, which is not in scope",
                    rule.id, rule.path.point
                ),
            ));
        }
    }
    Ok(())
}

/// ADR-020: a root expectation asserts exactly the declared components, and a component
/// selector must name a declared component, so an approved rule is satisfiable.
fn check_expectations(
    candidate: &Contract,
    baseline: Option<&BaselineSet>,
) -> Result<(), ApiError> {
    let mut plan = baseline.map_or_else(Vec::new, baseline_plan);
    plan.extend(contract_plan(&candidate.scenarios));
    for rule in &candidate.rules {
        let (Some(scenario), Some(expected)) = (&rule.scenario, &rule.expected) else {
            continue;
        };
        let Some(point) = plan
            .iter()
            .find(|p| p.scenario_id == *scenario && p.point == rule.path.point)
        else {
            continue;
        };
        if rule.path.segments.is_empty() && !expected.has_exactly(&point.components) {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "rule {:?}: a root expectation must have exactly the declared components {:?}",
                    rule.id, point.components
                ),
            ));
        }
        if let Some(Segment::Component(name)) = rule.path.segments.first()
            && !point.components.contains(name)
        {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "rule {:?}: component {name:?} is not declared at the point",
                    rule.id
                ),
            ));
        }
    }
    Ok(())
}
