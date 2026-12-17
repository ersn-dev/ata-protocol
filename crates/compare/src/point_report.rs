//! Compares one planned point with its target observation under the contract rules.

use ata_types::compare::{Diff, DiffKind, Outcome, PlannedPoint, PointReport, Status};
use ata_types::contract::{
    Category, CompareSettings, Contract, Segment, Selected, push_segment, select,
};
use ata_types::scenario::Observation;

use super::value_diff::{Comparison, subtree_diffs};

pub(super) fn point_report(
    contract: &Contract,
    applied: &mut [bool],
    warnings: &mut Vec<String>,
    planned: PlannedPoint,
    target: Option<Observation>,
    absent: Status,
    reproduction: bool,
) -> PointReport {
    let settings = if reproduction {
        CompareSettings::default()
    } else {
        contract.compare
    };
    let prefix = format!("{}:$", planned.point);
    let mut outcomes = Vec::new();
    let mut covered = Vec::new();
    for (index, rule) in contract.rules.iter().enumerate() {
        if (reproduction && rule.category != Category::Excluded)
            || !rule.applies(&planned.scenario_id, &planned.point)
        {
            continue;
        }
        let segments = &rule.path.segments;
        let rule_path = rule.path.render();
        let mut outcome = Outcome {
            category: rule.category,
            rule_id: Some(rule.id.clone()),
            path: Some(rule_path.clone()),
            status: absent,
            expectation: rule.expected_json.clone(),
            differences: Vec::new(),
        };
        if rule.category == Category::NewRequirement {
            applied[index] = true;
            if planned.baseline.is_some() {
                warnings.push(format!(
                    "rule {:?}: new-requirement cannot apply to a point with a baseline",
                    rule.id
                ));
                if target.is_some() {
                    outcome.status = Status::Mismatch;
                    outcome.differences.push(Diff {
                        path: rule_path,
                        kind: DiffKind::Value,
                        expected: None,
                        actual: None,
                    });
                }
                outcomes.push(outcome);
                continue;
            }
            if let Some(target_obs) = &target {
                let expected = rule
                    .expected
                    .as_ref()
                    .expect("new-requirement rule has expected");
                let in_expected = Selected::Root(expected.clone());
                let in_target = Selected::Root(target_obs.clone());
                outcome.differences =
                    subtree_diffs(settings, Some(&in_expected), Some(&in_target), &rule_path);
                outcome.status = if outcome.differences.is_empty() {
                    Status::MeetsRequirement
                } else {
                    Status::Mismatch
                };
            }
            covered.push(rule_path);
            outcomes.push(outcome);
            continue;
        }
        let Some(baseline) = &planned.baseline else {
            if rule.category == Category::Excluded && segments.is_empty() {
                applied[index] = true;
                if target.is_some() {
                    outcome.status = Status::Excluded;
                }
                covered.push(rule_path);
                outcomes.push(outcome);
                continue;
            }
            warnings.push(format!(
                "rule {:?}: {} requires a baseline",
                rule.id,
                rule.category.as_str()
            ));
            if rule.category != Category::Excluded {
                applied[index] = true;
                if target.is_some() {
                    outcome.status = Status::Mismatch;
                    outcome.differences.push(Diff {
                        path: rule_path,
                        kind: DiffKind::Value,
                        expected: None,
                        actual: None,
                    });
                }
            } else if target.is_some() {
                outcome.status = Status::NotRun;
            }
            outcomes.push(outcome);
            continue;
        };

        let in_baseline = select(baseline, segments);
        let in_target = target.as_ref().map(|target| select(target, segments));
        let in_expected = rule.expected.as_ref().map(|e| select(e, segments));
        // Baseline equality depends only on the approved assertion and the baseline.
        if let (Some(Ok(expected)), Ok(base)) = (&in_expected, &in_baseline)
            && subtree_diffs(settings, expected.as_ref(), base.as_ref(), &rule_path).is_empty()
        {
            warnings.push(format!(
                "rule {:?}: the expectation at {rule_path} equals the baseline",
                rule.id
            ));
        }
        // A selector must resolve uniquely in all applicable observations. If it doesn't, its
        // subtree remains in preserve and the report must fail, even if preserve matches.
        let ambiguity = in_baseline
            .as_ref()
            .err()
            .into_iter()
            .chain(in_target.as_ref().and_then(|result| result.as_ref().err()))
            .chain(
                in_expected
                    .as_ref()
                    .and_then(|result| result.as_ref().err()),
            )
            .map(|ambiguous| ambiguous.segment)
            .min();
        if let Some(segment) = ambiguity {
            // An ambiguous exclusion or permission grants nothing and remains unapplied unless
            // another selected point resolves it uniquely. Assertions still report a mismatch.
            let is_relaxation = matches!(rule.category, Category::Excluded | Category::MayDiffer);
            applied[index] |= !is_relaxation;
            if target.is_some() {
                if is_relaxation {
                    outcome.status = Status::NotRun;
                } else {
                    let mut path = prefix.clone();
                    for part in &segments[..segment] {
                        push_segment(&mut path, part);
                    }
                    outcome.status = Status::Mismatch;
                    outcome.differences.push(Diff {
                        path,
                        kind: DiffKind::Value,
                        expected: None,
                        actual: None,
                    });
                }
            }
            warnings.push(format!(
                "rule {:?}: selector {rule_path} does not resolve uniquely",
                rule.id
            ));
            outcomes.push(outcome);
            continue;
        }
        let located = matches!(in_baseline, Ok(Some(_))) || matches!(in_target, Some(Ok(Some(_))));
        if matches!(rule.category, Category::Excluded | Category::MayDiffer) && !located {
            continue;
        }
        applied[index] = true;
        if let Some(Ok(actual)) = &in_target {
            match rule.category {
                Category::MustChange => {
                    let expected = in_expected
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .expect("must-change has resolved expected");
                    outcome.differences =
                        subtree_diffs(settings, expected.as_ref(), actual.as_ref(), &rule_path);
                    outcome.status = if outcome.differences.is_empty() {
                        Status::MeetsNewExpectation
                    } else {
                        Status::Mismatch
                    };
                }
                Category::MayDiffer => {
                    let base = in_baseline.as_ref().expect("resolved baseline");
                    outcome.differences =
                        subtree_diffs(settings, base.as_ref(), actual.as_ref(), &rule_path);
                    outcome.status = if outcome.differences.is_empty() {
                        Status::Match
                    } else {
                        Status::DiffersAsAllowed
                    };
                }
                Category::Excluded => {
                    outcome.status = Status::Excluded;
                }
                Category::Preserve | Category::NewRequirement => {
                    unreachable!("preserve is implicit and new-requirement is handled above")
                }
            }
        }
        covered.push(rule_path);
        outcomes.push(outcome);
    }
    let root_covered = covered.contains(&prefix);
    let remainder = !root_covered
        && planned.components.iter().any(|component| {
            let mut path = prefix.clone();
            push_segment(&mut path, &Segment::Component(component.clone()));
            !covered.contains(&path)
        });
    if remainder {
        let mut outcome = Outcome {
            category: Category::Preserve,
            rule_id: None,
            path: None,
            status: absent,
            expectation: None,
            differences: Vec::new(),
        };
        if let Some(baseline) = &planned.baseline {
            if let Some(target) = &target {
                let mut comparison = Comparison::new(settings, &covered);
                comparison.exact = reproduction;
                comparison.observation(&prefix, &planned.components, baseline, target);
                outcome.differences = comparison.diffs;
                outcome.status = if outcome.differences.is_empty() {
                    Status::Match
                } else {
                    Status::Mismatch
                };
            }
        } else {
            warnings.push(format!(
                "point {prefix} has no baseline and no root new-requirement or excluded rule"
            ));
            if target.is_some() {
                outcome.status = Status::Mismatch;
                outcome.differences.push(Diff {
                    path: prefix,
                    kind: DiffKind::Value,
                    expected: None,
                    actual: None,
                });
            }
        }
        outcomes.push(outcome);
    }
    let show = outcomes
        .iter()
        .any(|o| o.rule_id.is_some() || o.status != Status::Match);
    let shown_baseline = if show { planned.baseline } else { None };
    PointReport {
        scenario_id: planned.scenario_id,
        point: planned.point,
        outcomes,
        baseline_kind: shown_baseline.as_ref().map(|_| "reproduced".into()),
        baseline: shown_baseline,
        target: if show { target } else { None },
    }
}
