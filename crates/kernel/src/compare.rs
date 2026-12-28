//! Built-in point-keyed comparison under a migration contract (ADR-020).
//!
//! Pairs target records with the kernel's plan by `(scenario_id, point)` only; reports
//! completeness problems separately from behavioral differences.
//! The rest of the kernel sees only the `Comparator` trait; front ends pass this implementation.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use ata_types::compare::{
    Comparator, CompareReport, CompareRequest, Diff, DiffKind, Outcome, PlannedPoint, PointReport,
    Status, Unexpected, UnexpectedKind,
};
use ata_types::contract::{
    Category, CompareSettings, Contract, Rule, Segment, Selected, push_segment, select,
};
use ata_types::scenario::{Observation, Outcome as Result_, PointObservation};
use ata_types::value::{Data, Value};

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

fn point_report(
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
        if (reproduction && !matches!(rule.category, Category::Excluded | Category::MatchType))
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
            accepted_by: None,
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
                    if !settings.is_exact() {
                        outcome.differences = subtree_diffs(
                            CompareSettings::default(),
                            Some(&in_expected),
                            Some(&in_target),
                            &rule_path,
                        );
                    }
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
            let is_relaxation = is_relaxation(rule.category);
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
        if is_relaxation(rule.category) && !located {
            continue;
        }
        applied[index] = true;
        if let Some(Ok(actual)) = &in_target {
            // What the rule accepts stays listed, however loose the comparison is (§3.7).
            let from_baseline = || {
                let base = in_baseline.as_ref().expect("resolved baseline");
                let exact = CompareSettings::default();
                subtree_diffs(exact, base.as_ref(), actual.as_ref(), &rule_path)
            };
            match rule.category {
                Category::MustChange => {
                    let expected = in_expected
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .expect("must-change has resolved expected");
                    outcome.differences =
                        subtree_diffs(settings, expected.as_ref(), actual.as_ref(), &rule_path);
                    outcome.status = if outcome.differences.is_empty() {
                        outcome.differences = from_baseline();
                        if outcome.differences.is_empty() && !settings.is_exact() {
                            outcome.differences = subtree_diffs(
                                CompareSettings::default(),
                                expected.as_ref(),
                                actual.as_ref(),
                                &rule_path,
                            );
                        }
                        Status::MeetsNewExpectation
                    } else {
                        Status::Mismatch
                    };
                }
                Category::MayDiffer | Category::MatchType => {
                    let base = in_baseline.as_ref().expect("resolved baseline");
                    outcome.differences =
                        subtree_diffs(settings, base.as_ref(), actual.as_ref(), &rule_path);
                    outcome.status = if rule.category == Category::MatchType
                        && !same_type(base.as_ref(), actual.as_ref())
                    {
                        Status::Mismatch
                    } else if outcome.differences.is_empty() {
                        Status::Match
                    } else {
                        Status::DiffersAsAllowed
                    };
                    if !settings.is_exact() {
                        outcome.differences = from_baseline();
                    }
                }
                Category::Excluded => {
                    outcome.status = Status::Excluded;
                    if !reproduction {
                        outcome.differences = from_baseline();
                    }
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
            accepted_by: None,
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
                if outcome.status == Status::Match && !settings.is_exact() {
                    let mut comparison = Comparison::new(CompareSettings::default(), &covered);
                    comparison.observation(&prefix, &planned.components, baseline, target);
                    outcome.differences = comparison.diffs;
                }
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
        .any(|o| o.rule_id.is_some() || o.status != Status::Match || !o.differences.is_empty());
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

/// Whether rules of this category only loosen the comparison, so one that selects nothing or
/// nothing unique grants nothing.
const fn is_relaxation(category: Category) -> bool {
    matches!(
        category,
        Category::Excluded | Category::MayDiffer | Category::MatchType
    )
}

/// Whether both sides hold a value of the same ADR-015 type; what is in it does not count.
fn same_type(expected: Option<&Selected>, actual: Option<&Selected>) -> bool {
    let (Some(Selected::Value(expected)), Some(Selected::Value(actual))) = (expected, actual)
    else {
        return false;
    };
    match (&expected.data, &actual.data) {
        (Data::Extension { tag: one, .. }, Data::Extension { tag: other, .. }) => one == other,
        (one, other) => std::mem::discriminant(one) == std::mem::discriminant(other),
    }
}

/// How `target` differs from the expectation of `rule` under exact settings.
pub(crate) fn expectation_diffs(rule: &Rule, target: &Observation) -> Vec<Diff> {
    let segments = &rule.path.segments;
    let expected = rule.expected.as_ref().map(|e| select(e, segments));
    match (expected, select(target, segments)) {
        (Some(Ok(expected)), Ok(actual)) => subtree_diffs(
            CompareSettings::default(),
            expected.as_ref(),
            actual.as_ref(),
            &rule.path.render(),
        ),
        _ => Vec::new(),
    }
}

/// Compare the subtree at `path` of an expectation (or baseline) with the same subtree
/// of the target. An absent target subtree is a `missing` difference.
fn subtree_diffs(
    settings: CompareSettings,
    expected: Option<&Selected>,
    actual: Option<&Selected>,
    path: &str,
) -> Vec<Diff> {
    let mut comparison = Comparison::new(settings, &[]);
    comparison.at(path);
    match (expected, actual) {
        (Some(expected), Some(actual)) => comparison.nodes(expected, actual),
        (Some(expected), None) => {
            let text = node_text(expected);
            comparison.diff(DiffKind::Missing, text, None);
        }
        (None, Some(actual)) => {
            let text = node_text(actual);
            comparison.diff(DiffKind::Extra, None, text);
        }
        (None, None) => {}
    }
    comparison.diffs
}

fn node_text(node: &Selected) -> Option<String> {
    match node {
        Selected::Root(observation) => Some(
            ata_types::json::canonical_json(&observation.to_json()).expect("canonical observation"),
        ),
        Selected::Outcome(outcome) => {
            Some(ata_types::json::canonical_json(&outcome.to_json()).expect("canonical outcome"))
        }
        Selected::Value(value) => Some(value.to_canonical_without_native()),
        Selected::Kind(kind) => Some(string(kind)),
        Selected::Native(native) => native.as_deref().map(string),
        Selected::Message(message) => message.as_deref().map(string),
    }
}

fn string(text: &str) -> String {
    Value {
        data: Data::String(text.to_owned()),
        native: None,
    }
    .to_canonical()
}

enum Work<'a> {
    Descend(Option<String>, Option<&'a Value>, Option<&'a Value>),
    Ascend(usize),
    LeaveAmbiguousMap,
}

struct Comparison<'a, 'c> {
    settings: CompareSettings,
    covered: &'c [String],
    exact: bool,
    diffs: Vec<Diff>,
    path: String,
    work: Vec<Work<'a>>,
    ambiguous_map: Option<usize>,
}

impl<'a, 'c> Comparison<'a, 'c> {
    fn new(settings: CompareSettings, covered: &'c [String]) -> Self {
        Self {
            settings,
            covered,
            exact: false,
            diffs: Vec::new(),
            path: String::new(),
            work: Vec::new(),
            ambiguous_map: None,
        }
    }

    fn at(&mut self, path: &str) {
        self.path.clear();
        self.path.push_str(path);
    }

    fn skip(&self) -> bool {
        self.ambiguous_map.is_none() && self.covered.contains(&self.path)
    }

    fn diff(&mut self, kind: DiffKind, expected: Option<String>, actual: Option<String>) {
        if let Some(len) = self.ambiguous_map {
            let parent = &self.path[..len];
            if !self.diffs.last().is_some_and(|diff| diff.path == parent) {
                self.diffs.push(Diff {
                    path: parent.to_owned(),
                    kind: DiffKind::Value,
                    expected: None,
                    actual: None,
                });
            }
            return;
        }
        self.diffs.push(Diff {
            path: self.path.clone(),
            kind,
            expected,
            actual,
        });
    }

    /// The default preserve remainder: result first, then declared components in order.
    fn observation(
        &mut self,
        prefix: &str,
        components: &[String],
        expected: &'a Observation,
        actual: &'a Observation,
    ) {
        let order = components
            .iter()
            .filter(|c| *c == "result")
            .chain(components.iter().filter(|c| *c != "result"));
        for component in order {
            self.at(prefix);
            push_segment(&mut self.path, &Segment::Component(component.clone()));
            if self.skip() {
                continue;
            }
            if component == "result" {
                match (&expected.result, &actual.result) {
                    (Some(e), Some(a)) => self.outcome(e, a),
                    _ => {
                        unreachable!("planned and usable observations have the declared components")
                    }
                }
            } else {
                match (expected.values.get(component), actual.values.get(component)) {
                    (Some(e), Some(a)) => {
                        self.value(Some(e), Some(a));
                        self.walk();
                    }
                    _ => {
                        unreachable!("planned and usable observations have the declared components")
                    }
                }
            }
        }
    }

    fn nodes(&mut self, expected: &'a Selected, actual: &'a Selected) {
        match (expected, actual) {
            (Selected::Outcome(e), Selected::Outcome(a)) => self.outcome(e, a),
            (Selected::Value(e), Selected::Value(a)) => {
                self.value(Some(e), Some(a));
                self.walk();
            }
            (Selected::Kind(e), Selected::Kind(a)) if e != a => {
                self.diff(DiffKind::ErrorKind, Some(string(e)), Some(string(a)));
            }
            (Selected::Native(e), Selected::Native(a)) if e != a => {
                self.diff(
                    DiffKind::ErrorKind,
                    e.as_deref().map(string),
                    a.as_deref().map(string),
                );
            }
            (Selected::Message(e), Selected::Message(a)) if e != a => {
                self.diff(
                    DiffKind::Message,
                    e.as_deref().map(string),
                    a.as_deref().map(string),
                );
            }
            (Selected::Root(e), Selected::Root(a)) => {
                // A root expectation asserts exactly its components (checked at proposal).
                let prefix = self.path.clone();
                match (&e.result, &a.result) {
                    (Some(x), Some(y)) => {
                        self.at(&prefix);
                        self.path.push_str(".result");
                        self.outcome(x, y);
                    }
                    (Some(x), None) => {
                        self.at(&prefix);
                        self.path.push_str(".result");
                        let text = ata_types::json::canonical_json(&x.to_json()).ok();
                        self.diff(DiffKind::Missing, text, None);
                    }
                    (None, Some(y)) => {
                        self.at(&prefix);
                        self.path.push_str(".result");
                        let text = ata_types::json::canonical_json(&y.to_json()).ok();
                        self.diff(DiffKind::Extra, None, text);
                    }
                    (None, None) => {}
                }
                for (name, x) in &e.values {
                    self.at(&prefix);
                    push_segment(&mut self.path, &Segment::Component(name.clone()));
                    self.value(Some(x), a.values.get(name));
                    self.walk();
                }
                for (name, y) in a.values.iter().filter(|(n, _)| !e.values.contains_key(*n)) {
                    self.at(&prefix);
                    push_segment(&mut self.path, &Segment::Component(name.clone()));
                    self.value(None, Some(y));
                }
            }
            _ => {}
        }
    }

    fn outcome(&mut self, expected: &'a Result_, actual: &'a Result_) {
        let base = self.path.clone();
        match (expected, actual) {
            (Result_::Ok(expected), Result_::Ok(actual)) => {
                self.path.push_str(".ok");
                if !self.skip() {
                    self.value(Some(expected), Some(actual));
                    self.walk();
                }
            }
            (Result_::Error(expected), Result_::Error(actual)) => {
                self.path.push_str(".error");
                if self.skip() {
                    return;
                }
                let error = self.path.clone();
                if expected.kind != actual.kind {
                    self.path.push_str(".kind");
                    if !self.skip() {
                        self.diff(
                            DiffKind::ErrorKind,
                            Some(string(&expected.kind)),
                            Some(string(&actual.kind)),
                        );
                    }
                }
                self.at(&error);
                if self.settings.error_native && expected.native != actual.native {
                    self.path.push_str(".native");
                    if !self.skip() {
                        self.diff(
                            DiffKind::ErrorKind,
                            expected.native.as_deref().map(string),
                            actual.native.as_deref().map(string),
                        );
                    }
                }
                self.at(&error);
                if self.settings.messages && expected.message != actual.message {
                    self.path.push_str(".message");
                    if !self.skip() {
                        self.diff(
                            DiffKind::Message,
                            expected.message.as_deref().map(string),
                            actual.message.as_deref().map(string),
                        );
                    }
                }
            }
            (expected, actual) => {
                let kind = |result: &Result_| match result {
                    Result_::Ok(_) => "ok",
                    Result_::Error(_) => "error",
                };
                self.diff(
                    DiffKind::ErrorKind,
                    Some(string(kind(expected))),
                    Some(string(kind(actual))),
                );
            }
        }
        self.at(&base);
    }

    fn values(&mut self, kind: DiffKind, expected: Option<&Value>, actual: Option<&Value>) {
        if self.ambiguous_map.is_some() {
            return self.diff(kind, None, None);
        }
        self.diff(
            kind,
            expected.map(Value::to_canonical_without_native),
            actual.map(Value::to_canonical_without_native),
        );
    }

    fn walk(&mut self) {
        while let Some(item) = self.work.pop() {
            match item {
                Work::Ascend(len) => self.path.truncate(len),
                Work::LeaveAmbiguousMap => self.ambiguous_map = None,
                Work::Descend(segment, expected, actual) => {
                    self.work.push(Work::Ascend(self.path.len()));
                    if let Some(segment) = segment {
                        self.path.push_str(&segment);
                    } else if self.ambiguous_map.is_none() {
                        self.ambiguous_map = Some(self.path.len());
                        self.work.push(Work::LeaveAmbiguousMap);
                    }
                    if !self.skip() {
                        self.value(expected, actual);
                    }
                }
            }
        }
    }

    fn value(&mut self, expected: Option<&'a Value>, actual: Option<&'a Value>) {
        let (expected, actual) = match (expected, actual) {
            (Some(expected), Some(actual)) => (expected, actual),
            (Some(expected), None) => return self.values(DiffKind::Missing, Some(expected), None),
            (None, Some(actual)) => return self.values(DiffKind::Extra, None, Some(actual)),
            (None, None) => return,
        };
        if self.exact && expected.native != actual.native {
            self.diff(DiffKind::Value, None, None);
        }
        let kind = match (&expected.data, &actual.data) {
            (Data::List(left), Data::List(right)) => return self.list(left, right),
            (Data::Map(left), Data::Map(right)) => {
                if !self.map(left, right) {
                    return;
                }
                DiffKind::Value
            }
            (Data::Null, Data::Null) => return,
            (Data::Bool(left), Data::Bool(right)) if left == right => return,
            (Data::Int(left), Data::Int(right)) if left == right => return,
            (Data::Float(left), Data::Float(right))
                if left.to_bits() == right.to_bits() || (left.is_nan() && right.is_nan()) =>
            {
                return;
            }
            (Data::String(left), Data::String(right)) if left == right => return,
            (Data::Bytes(left), Data::Bytes(right)) if left == right => return,
            (Data::Extension { tag: left, .. }, Data::Extension { tag: right, .. })
                if left != right =>
            {
                DiffKind::Type
            }
            (Data::Extension { payload: left, .. }, Data::Extension { payload: right, .. })
                if left == right =>
            {
                return;
            }
            (left, right) if std::mem::discriminant(left) == std::mem::discriminant(right) => {
                DiffKind::Value
            }
            _ => DiffKind::Type,
        };
        self.values(kind, Some(expected), Some(actual));
    }

    fn list(&mut self, expected: &'a [Value], actual: &'a [Value]) {
        if expected.len() != actual.len() {
            self.diff(
                DiffKind::Length,
                Some(expected.len().to_string()),
                Some(actual.len().to_string()),
            );
        }
        self.work
            .extend(expected.iter().zip(actual).enumerate().rev().map(
                |(index, (expected, actual))| {
                    let mut segment = String::new();
                    write!(segment, "[{index}]").expect("writing to a string cannot fail");
                    Work::Descend(Some(segment), Some(expected), Some(actual))
                },
            ));
    }

    /// Queue paired values and one-sided entries; return whether the shared keys moved.
    fn map(&mut self, expected: &'a [(Value, Value)], actual: &'a [(Value, Value)]) -> bool {
        #[derive(Default)]
        struct Entries {
            first: Option<usize>,
            expected_seen: bool,
            ambiguous: bool,
        }

        let expected_keys: Vec<_> = expected
            .iter()
            .map(|(key, _)| key.to_canonical_without_native())
            .collect();
        let actual_keys: Vec<_> = actual
            .iter()
            .map(|(key, _)| key.to_canonical_without_native())
            .collect();
        let mut positions: HashMap<&str, Entries> = HashMap::with_capacity(actual.len());
        let mut next = vec![None; actual.len()];
        for (i, key) in actual_keys.iter().enumerate().rev() {
            let entries = positions.entry(key).or_default();
            next[i] = entries.first.replace(i);
            entries.ambiguous |= next[i].is_some();
        }
        for key in &expected_keys {
            let entries = positions.entry(key).or_default();
            entries.ambiguous |= std::mem::replace(&mut entries.expected_seen, true);
        }
        let before = self.work.len();
        let mut reordered = false;
        let mut previous = None;
        for (key, (expected_key, expected)) in expected_keys.iter().zip(expected) {
            let entries = positions.get_mut(key.as_str()).expect("indexed key");
            let matched = entries.first.take().map(|i| {
                entries.first = next[i];
                next[i] = Some(i);
                if self.settings.key_order {
                    reordered |= previous.is_some_and(|previous| previous > i);
                    previous = Some(i);
                }
                reordered |=
                    self.exact && expected_key.to_canonical() != actual[i].0.to_canonical();
                &actual[i].1
            });
            let segment = (!entries.ambiguous).then(|| format!("{{{key}}}"));
            self.work
                .push(Work::Descend(segment, Some(expected), matched));
        }
        for (i, (key, (_, actual))) in actual_keys.iter().zip(actual).enumerate() {
            if next[i] != Some(i) {
                let segment = (!positions[key.as_str()].ambiguous).then(|| format!("{{{key}}}"));
                self.work.push(Work::Descend(segment, None, Some(actual)));
            }
        }
        self.work[before..].reverse();
        reordered
    }
}
