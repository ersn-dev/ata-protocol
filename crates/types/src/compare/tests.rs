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
