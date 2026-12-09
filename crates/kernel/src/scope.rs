use ata_types::api::{ApiError, ErrorCode};
use ata_types::baseline::BaselineSet;
use ata_types::compare::PlannedPoint;
use ata_types::contract::{Category, Contract, Segment};
use ata_types::scenario::Scenario;

use crate::error;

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
    let mut plan = baseline.map_or_else(Vec::new, BaselineSet::plan);
    plan.extend(contract_plan(&contract.scenarios));
    plan
}

pub(super) fn validate_contract_in_scope(
    candidate: &Contract,
    baseline: Option<&BaselineSet>,
) -> Result<(), ApiError> {
    let has_baseline_scenario =
        |id: &str| baseline.is_some_and(|b| b.scenarios.iter().any(|s| s.scenario_id == id));
    for scenario in &candidate.scenarios {
        if has_baseline_scenario(&scenario.scenario_id) {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "x-scenarios entry {} already has a baseline; use must-change instead",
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
                        "rule {:?}: new-requirement scenario {scenario_id} must be declared in x-scenarios",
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
            if !(rule.category == Category::OutOfScope && rule.path.segments.is_empty()) {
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
        } else if !baseline.is_some_and(|b| b.declares(scenario_id, &rule.path.point)) {
            return Err(error(
                ErrorCode::InvalidRequest,
                format!(
                    "rule {:?} selects scenario {scenario_id} at point {:?}, which is not in scope",
                    rule.id, rule.path.point
                ),
            ));
        }
    }
    check_expectations(candidate, baseline)
}

/// ADR-020: a root expectation asserts exactly the declared components, and a component
/// selector must name a declared component, so an approved rule is satisfiable.
fn check_expectations(
    candidate: &Contract,
    baseline: Option<&BaselineSet>,
) -> Result<(), ApiError> {
    let mut plan = baseline.map_or_else(Vec::new, BaselineSet::plan);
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
