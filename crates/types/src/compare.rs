//! Point-keyed comparison under a migration contract (ADR-020) and its report.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::contract::{Category, CompareSettings, Contract};
use crate::decisions::AcceptedBy;
use crate::scenario::{ExecutionReply, Observation, Outcome as ResultOutcome};

/// Where the comparison settings in force came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonSource {
    /// ATA's strictest built-in default.
    Default,
    /// The tool manifest's `targets.<target>.sources.<source>.compare` setting.
    Tool,
    /// An approved unit migration contract.
    Contract,
}

impl ComparisonSource {
    /// The wire/label name.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Tool => "tool",
            Self::Contract => "contract",
        }
    }
}

/// Comparison settings in force and where they came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparisonInForce {
    /// The active comparison settings.
    pub settings: CompareSettings,
    /// Where `settings` came from.
    pub source: ComparisonSource,
}

impl Default for ComparisonInForce {
    fn default() -> Self {
        Self {
            settings: CompareSettings::default(),
            source: ComparisonSource::Default,
        }
    }
}

/// Counts of failing points grouped by error tier and other failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ErrorTierSummary {
    /// Failing points with an `error-kind` difference (excluding `.result.error.native`).
    pub error_kind: usize,
    /// Failing points with a `.result.error.native` difference.
    pub native: usize,
    /// Failing points with a `message` difference.
    pub message: usize,
    /// Failing points with other differences, missing/not-run outcomes, or report-level
    /// unexpected/failure records.
    pub other: usize,
}

impl ErrorTierSummary {
    /// Whether the report failed exclusively on error messages.
    pub const fn only_messages(&self) -> bool {
        self.message > 0 && self.error_kind == 0 && self.native == 0 && self.other == 0
    }

    /// Whether any failing point hit an error tier (`error-kind`, `native`, or `message`).
    pub const fn has_error_tiers(&self) -> bool {
        self.error_kind > 0 || self.native > 0 || self.message > 0
    }
}

/// Outcome status of one category outcome at one point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Equal to the baseline.
    Match,
    /// Permitted difference at an allowed sub-path.
    DiffersAsAllowed,
    /// Excluded; not compared or verified.
    Excluded,
    /// The target meets the approved expectation.
    MeetsNewExpectation,
    /// The target meets the approved baseline-free requirement.
    MeetsRequirement,
    /// A failed behavioral comparison.
    Mismatch,
    /// A valid reply covered the scenario without a usable record for this point.
    Missing,
    /// The point was not attempted.
    NotRun,
}

impl Status {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::DiffersAsAllowed => "differs-as-allowed",
            Self::Excluded => "excluded",
            Self::MeetsNewExpectation => "meets-new-expectation",
            Self::MeetsRequirement => "meets-requirement",
            Self::Mismatch => "mismatch",
            Self::Missing => "missing",
            Self::NotRun => "not-run",
        }
    }
}

/// What kind of difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// Different core types.
    Type,
    /// Same type, different value.
    Value,
    /// Present in the expected side, absent in the target.
    Missing,
    /// Absent in the expected side, present in the target.
    Extra,
    /// Lists of different lengths.
    Length,
    /// Different error kinds, or a return against an error.
    ErrorKind,
    /// Different error messages.
    Message,
}

impl DiffKind {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Value => "value",
            Self::Missing => "missing",
            Self::Extra => "extra",
            Self::Length => "length",
            Self::ErrorKind => "error-kind",
            Self::Message => "message",
        }
    }
}

/// One difference at a point-qualified path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// Where, e.g. `after-call:$.result.ok[2]`.
    pub path: String,
    /// What kind.
    pub kind: DiffKind,
    /// Baseline or expectation side as canonical JSON text, when present.
    pub expected: Option<String>,
    /// Target side as canonical JSON text, when present.
    pub actual: Option<String>,
}

/// One category outcome at a point.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// Contract category.
    pub category: Category,
    /// Rule id; absent for the default preserve remainder.
    pub rule_id: Option<String>,
    /// Rule selector path; absent for the default preserve remainder.
    pub path: Option<String>,
    /// Result of this check.
    pub status: Status,
    /// The approved expectation, for `must-change` or `new-requirement`.
    pub expectation: Option<Json>,
    /// With `mismatch`, what fails; with any other status, how the target differs from the
    /// baseline although a rule or a comparison setting accepts it.
    pub differences: Vec<Diff>,
    /// Whose decision accepted `differences`; the kernel sets it, not the comparator.
    pub accepted_by: Option<AcceptedBy>,
}

impl Outcome {
    /// Whether the target differs from the baseline here and that was accepted.
    pub fn accepts_difference(&self) -> bool {
        self.status != Status::Mismatch && !self.differences.is_empty()
    }
}

/// All outcomes at one planned point, in plan order.
#[derive(Debug, Clone)]
pub struct PointReport {
    /// Scenario id.
    pub scenario_id: String,
    /// Point name.
    pub point: String,
    /// Outcomes: explicit rules in rule order, then the preserve remainder.
    pub outcomes: Vec<Outcome>,
    /// How the baseline was produced (`reproduced` or `observed`), when present.
    pub baseline_kind: Option<String>,
    /// Diagnostic projection of the baseline, on points with rules or mismatches.
    pub baseline: Option<Observation>,
    /// Diagnostic projection of the target observation, on points with rules or mismatches.
    pub target: Option<Observation>,
}

impl PointReport {
    /// `mismatch` if any outcome mismatches, else the most severe other status.
    pub fn verdict(&self) -> Status {
        self.outcomes
            .iter()
            .map(|outcome| outcome.status)
            .max()
            .unwrap_or(Status::Match)
    }
}

/// Why a record or failure could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnexpectedKind {
    /// A key outside the plan.
    Extra,
    /// A repeated planned key.
    Duplicate,
    /// A planned key whose components differ from the declaration.
    Unusable,
    /// An observation for a scenario that was also reported as failed.
    Conflicting,
    /// A failure for a scenario that was not assigned, or a repeated failure.
    InvalidFailure,
}

impl UnexpectedKind {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Extra => "extra",
            Self::Duplicate => "duplicate",
            Self::Unusable => "unusable",
            Self::Conflicting => "conflicting",
            Self::InvalidFailure => "invalid-failure",
        }
    }
}

/// A completeness problem, in receipt order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unexpected {
    /// Scenario id as received.
    pub scenario_id: String,
    /// Point name as received; absent for failure records.
    pub point: Option<String>,
    /// What was wrong.
    pub kind: UnexpectedKind,
}

/// A planned point and its optional baseline.
#[derive(Debug, Clone)]
pub struct PlannedPoint {
    /// Scenario id.
    pub scenario_id: String,
    /// Point name.
    pub point: String,
    /// Declared components.
    pub components: Vec<String>,
    /// The original observation, absent for baseline-free `new-requirement` scenarios.
    pub baseline: Option<Observation>,
}

/// Everything one comparison needs.
#[derive(Debug, Clone)]
pub struct CompareRequest {
    /// Expected points in plan order.
    pub plan: Vec<PlannedPoint>,
    /// The approved contract, or the implicit one.
    pub contract: Contract,
    /// `None` when the arm was not reached or its invocation failed (all points `not-run`).
    /// A valid reply covers the entire arm's plan, including omitted scenarios (`missing`).
    pub reply: Option<ExecutionReply>,
}

/// The comparison of one arm.
#[derive(Debug, Clone)]
pub struct CompareReport {
    /// Evidence arm kind (`visible` or `hidden`).
    pub arm_kind: String,
    /// One entry per planned point, in plan order.
    pub points: Vec<PointReport>,
    /// Completeness problems in receipt order.
    pub unexpected: Vec<Unexpected>,
    /// Failure reasons by scenario id, for diagnostics.
    pub failures: Vec<(String, String)>,
    /// Rules without an applicable location (they grant nothing).
    pub unapplied: Vec<String>,
    /// Warnings that never change a verdict.
    pub warnings: Vec<String>,
}

impl CompareReport {
    /// Counts of outcomes by status name; only nonzero entries.
    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        let mut counts = BTreeMap::new();
        for outcome in self.points.iter().flat_map(|p| &p.outcomes) {
            *counts.entry(outcome.status.as_str()).or_default() += 1;
        }
        counts
    }

    /// Add to `counts` how many outcomes list an accepted difference, by who accepted it.
    pub fn count_accepted(&self, counts: &mut BTreeMap<AcceptedBy, u64>) {
        for outcome in self.points.iter().flat_map(|p| &p.outcomes) {
            if let Some(by) = outcome.accepted_by.filter(|_| outcome.accepts_difference()) {
                *counts.entry(by).or_default() += 1;
            }
        }
    }

    /// Whether every planned point has a usable observation and nothing unexpected arrived.
    pub fn complete(&self) -> bool {
        self.unexpected.is_empty()
            && self.points.iter().all(|point| {
                point
                    .outcomes
                    .iter()
                    .all(|o| !matches!(o.status, Status::Missing | Status::NotRun))
            })
    }

    /// Whether no outcome is a mismatch.
    pub fn no_mismatch(&self) -> bool {
        self.points
            .iter()
            .flat_map(|p| &p.outcomes)
            .all(|o| o.status != Status::Mismatch)
    }

    /// Behavioral assertions actually evaluated: preserve against a baseline, must-change, or
    /// new-requirement. Permissions and exclusions are not assertions (ADR-019 nonvacuity).
    pub fn assertions(&self) -> usize {
        self.points
            .iter()
            .flat_map(|p| &p.outcomes)
            .filter(|o| {
                matches!(
                    o.category,
                    Category::Preserve | Category::MustChange | Category::NewRequirement
                ) && matches!(
                    o.status,
                    Status::Match
                        | Status::Mismatch
                        | Status::MeetsNewExpectation
                        | Status::MeetsRequirement
                )
            })
            .count()
    }

    /// Summarize failing points by error tier (`error-kind`, `native`, `message`) and other failures.
    pub fn error_tier_summary(&self) -> ErrorTierSummary {
        let mut summary = ErrorTierSummary::default();
        if !self.unexpected.is_empty() || !self.failures.is_empty() {
            summary.other += self.unexpected.len() + self.failures.len();
        }
        for point in &self.points {
            let mut has_error_kind = false;
            let mut has_native = false;
            let mut has_message = false;
            let mut has_other = false;
            for outcome in &point.outcomes {
                match outcome.status {
                    Status::Missing | Status::NotRun => {
                        has_other = true;
                    }
                    Status::Mismatch => {
                        if outcome.differences.is_empty() {
                            has_other = true;
                        }
                        for diff in &outcome.differences {
                            match diff.kind {
                                DiffKind::ErrorKind => {
                                    if diff.path.ends_with(".result.error.native") {
                                        has_native = true;
                                    } else {
                                        has_error_kind = true;
                                    }
                                }
                                DiffKind::Message => {
                                    has_message = true;
                                }
                                DiffKind::Type
                                | DiffKind::Value
                                | DiffKind::Missing
                                | DiffKind::Extra
                                | DiffKind::Length => {
                                    has_other = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if has_error_kind {
                summary.error_kind += 1;
            }
            if has_native {
                summary.native += 1;
            }
            if has_message {
                summary.message += 1;
            }
            if has_other {
                summary.other += 1;
            }
        }
        summary
    }

    /// Count compared points where both baseline and target returned an error while neither
    /// `messages` nor `error_native` is compared.
    pub fn errors_checked_by_kind_only(&self, settings: CompareSettings) -> u64 {
        if settings.messages || settings.error_native {
            return 0;
        }
        self.points
            .iter()
            .filter(|point| {
                let compared = point.outcomes.iter().any(|o| {
                    !matches!(
                        o.status,
                        Status::Excluded | Status::Missing | Status::NotRun
                    )
                });
                compared
                    && matches!(
                        point.baseline.as_ref().and_then(|o| o.result.as_ref()),
                        Some(ResultOutcome::Error(_))
                    )
                    && matches!(
                        point.target.as_ref().and_then(|o| o.result.as_ref()),
                        Some(ResultOutcome::Error(_))
                    )
            })
            .count() as u64
    }

    /// The report's points, unexpected records and diagnostics as JSON (evidence arm shape).
    pub fn to_json(&self) -> Json {
        let points: Vec<Json> = self.points.iter().map(point_json).collect();
        let unexpected: Vec<Json> = self
            .unexpected
            .iter()
            .map(|u| {
                let mut entry = json!({"scenario_id": u.scenario_id, "kind": u.kind.as_str()});
                if let Some(point) = &u.point {
                    entry["point"] = json!(point);
                }
                entry
            })
            .collect();
        let mut arm = json!({
            "kind": self.arm_kind,
            "counts": self.counts(),
            "points": points,
            "unexpected": unexpected,
        });
        if !self.failures.is_empty() {
            arm["x-failures"] = Json::Array(
                self.failures
                    .iter()
                    .map(|(id, reason)| json!({"scenario_id": id, "reason": reason}))
                    .collect(),
            );
        }
        arm["unapplied"] = json!(self.unapplied);
        arm["warnings"] = json!(self.warnings);
        arm
    }

    /// Reconstruct a comparison arm from its serialized `evidence:1` arm JSON.
    pub fn from_json(arm: &Json) -> Option<Self> {
        let arm_kind = arm.get("kind")?.as_str()?.to_owned();
        let points = arm
            .get("points")?
            .as_array()?
            .iter()
            .map(point_from_json)
            .collect::<Option<Vec<_>>>()?;
        let unexpected = match arm.get("unexpected").and_then(Json::as_array) {
            Some(items) => items
                .iter()
                .map(|u| {
                    let scenario_id = u.get("scenario_id")?.as_str()?.to_owned();
                    let point = u.get("point").and_then(Json::as_str).map(str::to_owned);
                    let kind = match u.get("kind")?.as_str()? {
                        "extra" => UnexpectedKind::Extra,
                        "duplicate" => UnexpectedKind::Duplicate,
                        "unusable" => UnexpectedKind::Unusable,
                        "conflicting" => UnexpectedKind::Conflicting,
                        "invalid-failure" => UnexpectedKind::InvalidFailure,
                        _ => return None,
                    };
                    Some(Unexpected {
                        scenario_id,
                        point,
                        kind,
                    })
                })
                .collect::<Option<Vec<_>>>()?,
            None => Vec::new(),
        };
        let failures = arm
            .get("x-failures")
            .and_then(Json::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|f| {
                        Some((
                            f.get("scenario_id")?.as_str()?.to_owned(),
                            f.get("reason")?.as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let unapplied = arm
            .get("unapplied")
            .and_then(Json::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let warnings = arm
            .get("warnings")
            .and_then(Json::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            arm_kind,
            points,
            unexpected,
            failures,
            unapplied,
            warnings,
        })
    }
}

fn point_from_json(point: &Json) -> Option<PointReport> {
    let scenario_id = point.get("scenario_id")?.as_str()?.to_owned();
    let point_name = point.get("point")?.as_str()?.to_owned();
    let outcomes = point
        .get("outcomes")?
        .as_array()?
        .iter()
        .map(outcome_from_json)
        .collect::<Option<Vec<_>>>()?;
    let baseline_kind = point
        .get("baseline_kind")
        .and_then(Json::as_str)
        .map(str::to_owned);
    let baseline = point
        .get("baseline")
        .and_then(|v| Observation::from_json(v).ok());
    let target = point
        .get("target")
        .and_then(|v| Observation::from_json(v).ok());
    Some(PointReport {
        scenario_id,
        point: point_name,
        outcomes,
        baseline_kind,
        baseline,
        target,
    })
}

fn outcome_from_json(o: &Json) -> Option<Outcome> {
    let category = match o.get("category")?.as_str()? {
        "preserve" => Category::Preserve,
        "may-differ" => Category::MayDiffer,
        "excluded" => Category::Excluded,
        "must-change" => Category::MustChange,
        "new-requirement" => Category::NewRequirement,
        _ => return None,
    };
    let status = match o.get("status")?.as_str()? {
        "match" => Status::Match,
        "differs-as-allowed" => Status::DiffersAsAllowed,
        "excluded" => Status::Excluded,
        "meets-new-expectation" => Status::MeetsNewExpectation,
        "meets-requirement" => Status::MeetsRequirement,
        "mismatch" => Status::Mismatch,
        "missing" => Status::Missing,
        "not-run" => Status::NotRun,
        _ => return None,
    };
    let rule_id = o.get("rule_id").and_then(Json::as_str).map(str::to_owned);
    let path = o.get("path").and_then(Json::as_str).map(str::to_owned);
    let expectation = o.get("expectation").cloned();
    let differences = match o.get("differences").and_then(Json::as_array) {
        Some(items) => items
            .iter()
            .map(|d| {
                let path = d.get("path")?.as_str()?.to_owned();
                let kind = match d.get("kind")?.as_str()? {
                    "type" => DiffKind::Type,
                    "value" => DiffKind::Value,
                    "missing" => DiffKind::Missing,
                    "extra" => DiffKind::Extra,
                    "length" => DiffKind::Length,
                    "error-kind" => DiffKind::ErrorKind,
                    "message" => DiffKind::Message,
                    _ => return None,
                };
                let expected = d.get("expected").and_then(Json::as_str).map(str::to_owned);
                let actual = d.get("actual").and_then(Json::as_str).map(str::to_owned);
                Some(Diff {
                    path,
                    kind,
                    expected,
                    actual,
                })
            })
            .collect::<Option<Vec<_>>>()?,
        None => Vec::new(),
    };
    let accepted_by = o
        .get("accepted_by")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    Some(Outcome {
        category,
        rule_id,
        path,
        status,
        expectation,
        differences,
        accepted_by,
    })
}

fn point_json(point: &PointReport) -> Json {
    let outcomes: Vec<Json> = point
        .outcomes
        .iter()
        .map(|o| {
            let mut entry = Map::new();
            entry.insert("category".into(), json!(o.category.as_str()));
            entry.insert("status".into(), json!(o.status.as_str()));
            if let Some(id) = &o.rule_id {
                entry.insert("rule_id".into(), json!(id));
            }
            if let Some(path) = &o.path {
                entry.insert("path".into(), json!(path));
            }
            if let Some(expectation) = &o.expectation {
                entry.insert("expectation".into(), expectation.clone());
            }
            if !o.differences.is_empty() {
                entry.insert(
                    "differences".into(),
                    Json::Array(o.differences.iter().map(diff_json).collect()),
                );
            }
            if let Some(by) = o.accepted_by {
                entry.insert("accepted_by".into(), json!(by));
            }
            Json::Object(entry)
        })
        .collect();
    let mut entry =
        json!({"scenario_id": point.scenario_id, "point": point.point, "outcomes": outcomes});
    if let Some(kind) = &point.baseline_kind {
        entry["baseline_kind"] = json!(kind);
    }
    if let Some(baseline) = &point.baseline {
        if point.baseline_kind.is_none() {
            entry["baseline_kind"] = json!("reproduced");
        }
        entry["baseline"] = baseline.to_json();
    }
    if let Some(target) = &point.target {
        entry["target"] = target.to_json();
    }
    entry
}

/// A difference as JSON; absent sides are omitted.
pub fn diff_json(diff: &Diff) -> Json {
    let mut entry = json!({"path": diff.path, "kind": diff.kind.as_str()});
    if let Some(expected) = &diff.expected {
        entry["expected"] = json!(expected);
    }
    if let Some(actual) = &diff.actual {
        entry["actual"] = json!(actual);
    }
    entry
}

/// Compares target observations against a baseline under a contract.
pub trait Comparator {
    /// Compare one arm.
    fn compare(&self, request: CompareRequest) -> CompareReport;

    /// Checks exact original replay, allowing only approved, unambiguous exclusions.
    fn reproduce(&self, request: CompareRequest) -> CompareReport;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::{ErrorInfo, Observation, Outcome as ResultOutcome};
    use crate::value::{Data, Value};

    fn error_obs(kind: &str, native: Option<&str>, message: Option<&str>) -> Observation {
        Observation {
            result: Some(ResultOutcome::Error(ErrorInfo {
                kind: kind.to_owned(),
                native: native.map(str::to_owned),
                message: message.map(str::to_owned),
            })),
            values: BTreeMap::new(),
        }
    }

    fn ok_obs() -> Observation {
        Observation {
            result: Some(ResultOutcome::Ok(Value {
                data: Data::Bool(true),
                native: None,
            })),
            values: BTreeMap::new(),
        }
    }

    fn point_with(
        status: Status,
        differences: Vec<Diff>,
        baseline: Option<Observation>,
        target: Option<Observation>,
    ) -> PointReport {
        PointReport {
            scenario_id: "sha256:0000000000000000000000000000000000000000000000000000000000000001"
                .into(),
            point: "after-call".into(),
            outcomes: vec![Outcome {
                category: Category::Preserve,
                rule_id: None,
                path: None,
                status,
                expectation: None,
                differences,
                accepted_by: None,
            }],
            baseline_kind: None,
            baseline,
            target,
        }
    }

    fn report_with(points: Vec<PointReport>) -> CompareReport {
        CompareReport {
            arm_kind: "visible".into(),
            points,
            unexpected: Vec::new(),
            failures: Vec::new(),
            unapplied: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn error_tier_summary_detects_only_messages() {
        let report = report_with(vec![point_with(
            Status::Mismatch,
            vec![Diff {
                path: "after-call:$.result.error.message".into(),
                kind: DiffKind::Message,
                expected: Some("\"old\"".into()),
                actual: Some("\"new\"".into()),
            }],
            None,
            None,
        )]);
        let summary = report.error_tier_summary();
        assert_eq!(
            summary,
            ErrorTierSummary {
                error_kind: 0,
                native: 0,
                message: 1,
                other: 0,
            }
        );
        assert!(summary.only_messages());
        assert!(summary.has_error_tiers());

        // Unexpected records or scenario failures disqualify only_messages().
        let mut with_unexpected = report.clone();
        with_unexpected.unexpected.push(Unexpected {
            scenario_id: "s".into(),
            point: None,
            kind: UnexpectedKind::Extra,
        });
        assert!(!with_unexpected.error_tier_summary().only_messages());

        let mut with_failure = report;
        with_failure.failures.push(("s".into(), "crash".into()));
        assert!(!with_failure.error_tier_summary().only_messages());
    }

    #[test]
    fn error_tier_summary_distinguishes_kind_native_message_and_other() {
        let report = report_with(vec![
            point_with(
                Status::Mismatch,
                vec![
                    Diff {
                        path: "after-call:$.result.error.kind".into(),
                        kind: DiffKind::ErrorKind,
                        expected: Some("\"value\"".into()),
                        actual: Some("\"type\"".into()),
                    },
                    Diff {
                        path: "after-call:$.result.error.native".into(),
                        kind: DiffKind::ErrorKind,
                        expected: Some("\"ValueError\"".into()),
                        actual: Some("\"TypeError\"".into()),
                    },
                    Diff {
                        path: "after-call:$.result.error.message".into(),
                        kind: DiffKind::Message,
                        expected: Some("\"a\"".into()),
                        actual: Some("\"b\"".into()),
                    },
                ],
                None,
                None,
            ),
            point_with(
                Status::Mismatch,
                vec![Diff {
                    path: "after-call:$.result".into(),
                    kind: DiffKind::ErrorKind,
                    expected: Some("\"ok\"".into()),
                    actual: Some("\"error\"".into()),
                }],
                None,
                None,
            ),
            point_with(
                Status::Mismatch,
                vec![Diff {
                    path: "after-call:$.result.ok".into(),
                    kind: DiffKind::Value,
                    expected: Some("1".into()),
                    actual: Some("2".into()),
                }],
                None,
                None,
            ),
            point_with(Status::Missing, Vec::new(), None, None),
            point_with(Status::Match, Vec::new(), None, None),
        ]);
        let summary = report.error_tier_summary();
        assert_eq!(
            summary,
            ErrorTierSummary {
                error_kind: 2,
                native: 1,
                message: 1,
                other: 2,
            }
        );
        assert!(!summary.only_messages());
        assert!(summary.has_error_tiers());
    }

    #[test]
    fn errors_checked_by_kind_only_counts_compared_error_pairs_when_relaxed() {
        let report = report_with(vec![
            point_with(
                Status::Match,
                Vec::new(),
                Some(error_obs("value", Some("ValueError"), Some("a"))),
                Some(error_obs("value", Some("InvalidInput"), Some("b"))),
            ),
            point_with(
                Status::Excluded,
                Vec::new(),
                Some(error_obs("value", None, None)),
                Some(error_obs("value", None, None)),
            ),
            point_with(
                Status::Missing,
                Vec::new(),
                Some(error_obs("value", None, None)),
                Some(error_obs("value", None, None)),
            ),
            point_with(Status::Match, Vec::new(), Some(ok_obs()), Some(ok_obs())),
            point_with(
                Status::Mismatch,
                Vec::new(),
                Some(error_obs("value", None, None)),
                Some(ok_obs()),
            ),
        ]);

        let kind_only = CompareSettings {
            key_order: true,
            messages: false,
            error_native: false,
        };
        assert_eq!(report.errors_checked_by_kind_only(kind_only), 1);

        let with_native = CompareSettings {
            key_order: true,
            messages: false,
            error_native: true,
        };
        assert_eq!(report.errors_checked_by_kind_only(with_native), 0);

        let with_messages = CompareSettings {
            key_order: true,
            messages: true,
            error_native: false,
        };
        assert_eq!(report.errors_checked_by_kind_only(with_messages), 0);
    }
}
