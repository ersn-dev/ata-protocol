//! Built-in point-keyed comparison under a migration contract (ADR-020).
//!
//! Pairs target records with the kernel's plan by `(scenario_id, point)` only; reports
//! completeness problems separately from behavioral differences.

use std::collections::{BTreeSet, HashMap};

use ata_types::compare::{
    Comparator, CompareReport, CompareRequest, Status, Unexpected, UnexpectedKind,
};
use ata_types::scenario::{Observation, PointObservation};

mod point_report;
mod value_diff;

use point_report::point_report;

/// The language-neutral comparator defined by ADR-020.
#[derive(Debug, Default)]
pub struct BuiltinComparator;

impl Comparator for BuiltinComparator {
    fn compare(&self, request: CompareRequest) -> CompareReport {
        compare(request, false)
    }

    fn reproduce(&self, request: CompareRequest) -> CompareReport {
        compare(request, true)
    }
}

fn compare(request: CompareRequest, reproduction: bool) -> CompareReport {
    let CompareRequest {
        plan,
        contract,
        reply,
    } = request;
    let mut unexpected = Vec::new();
    let mut failures = Vec::new();
    // Pair records with the plan.
    let planned: HashMap<(&str, &str), usize> = plan
        .iter()
        .enumerate()
        .map(|(i, p)| ((p.scenario_id.as_str(), p.point.as_str()), i))
        .collect();
    let assigned: BTreeSet<&str> = plan.iter().map(|p| p.scenario_id.as_str()).collect();
    let mut received: Vec<Option<Observation>> = vec![None; plan.len()];
    let mut unusable = vec![false; plan.len()];
    let mut failed: BTreeSet<String> = BTreeSet::new();
    let replied = reply.is_some();
    if let Some(reply) = reply {
        for failure in reply.failures {
            if !assigned.contains(failure.scenario_id.as_str())
                || !failed.insert(failure.scenario_id.clone())
            {
                unexpected.push(Unexpected {
                    scenario_id: failure.scenario_id,
                    point: None,
                    kind: UnexpectedKind::InvalidFailure,
                });
            } else {
                failures.push((failure.scenario_id, failure.reason));
            }
        }
        for PointObservation {
            scenario_id,
            point,
            observation,
            ..
        } in reply.observations
        {
            let kind = match planned.get(&(scenario_id.as_str(), point.as_str())) {
                None => Some(UnexpectedKind::Extra),
                Some(_) if failed.contains(&scenario_id) => Some(UnexpectedKind::Conflicting),
                Some(&i) if received[i].is_some() || unusable[i] => {
                    received[i] = None;
                    unusable[i] = true;
                    Some(UnexpectedKind::Duplicate)
                }
                Some(&i) if !observation.has_exactly(&plan[i].components) => {
                    unusable[i] = true;
                    Some(UnexpectedKind::Unusable)
                }
                Some(&i) => {
                    received[i] = Some(observation);
                    None
                }
            };
            if let Some(kind) = kind {
                unexpected.push(Unexpected {
                    scenario_id,
                    point: Some(point),
                    kind,
                });
            }
        }
    }
    // A conflicting observation also voids the failed scenario's other records.
    for (i, planned) in plan.iter().enumerate() {
        if failed.contains(&planned.scenario_id) {
            received[i] = None;
        }
    }

    let mut applied = vec![false; contract.rules.len()];
    let mut warnings = Vec::new();
    let points = plan
        .into_iter()
        .zip(received)
        .map(|(planned, target)| {
            let absent = if replied {
                Status::Missing
            } else {
                Status::NotRun
            };
            point_report(
                &contract,
                &mut applied,
                &mut warnings,
                planned,
                target,
                absent,
                reproduction,
            )
        })
        .collect();
    let unapplied = contract
        .rules
        .iter()
        .zip(applied)
        .filter(|(_, applied)| !applied)
        .map(|(rule, _)| rule.id.clone())
        .collect();
    CompareReport {
        arm_kind: "visible".into(),
        points,
        unexpected,
        failures,
        unapplied,
        warnings,
    }
}
