use std::collections::BTreeMap;

use ata_types::{
    api::CompareResponse,
    compare::{
        CompareReport, ComparisonInForce, ComparisonSource, Diff, DiffKind, Outcome, PointReport,
        Status,
    },
    contract::{Category, CompareSettings},
    state::GateEvent,
};

use super::*;

fn sample_gate(passed: bool, contract_digest: Option<&str>) -> GateEvent {
    GateEvent {
        unit: "calc".into(),
        at: "2026-12-15T00:00:00Z".into(),
        passed,
        inputs_digest: "sha256:0000000000000000000000000000000000000000000000000000000000000001"
            .into(),
        baseline_digest: Some(
            "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
        ),
        contract_digest: contract_digest.map(str::to_owned),
        policy_digest: None,
        original_revision: Some("r1".into()),
        target_revision: Some("t1".into()),
        plan_digest: None,
        observations_digest: None,
        report_digest: None,
        revealed_digest: None,
        counts: BTreeMap::from([("mismatch".into(), 1)]),
        reasons: Vec::new(),
    }
}

fn report_with_diffs(diffs: Vec<Vec<Diff>>) -> CompareReport {
    CompareReport {
        arm_kind: "visible".into(),
        points: diffs
            .into_iter()
            .enumerate()
            .map(|(i, differences)| PointReport {
                scenario_id: format!("sha256:{i:064x}"),
                point: "after-call".into(),
                outcomes: vec![Outcome {
                    category: Category::Preserve,
                    rule_id: None,
                    path: None,
                    status: if differences.is_empty() {
                        Status::Match
                    } else {
                        Status::Mismatch
                    },
                    expectation: None,
                    differences,
                }],
                baseline_kind: None,
                baseline: None,
                target: None,
            })
            .collect(),
        unexpected: Vec::new(),
        failures: Vec::new(),
        unapplied: Vec::new(),
        warnings: Vec::new(),
    }
}

#[test]
fn init_output_describes_default_and_tool_comparison() {
    let mut buf = Vec::new();
    write_init(
        &mut buf,
        "migrated",
        &[SourceDefaults {
            source: "python".into(),
            compare: None,
            may_differ: Vec::new(),
            policy: None,
        }],
        &[],
        Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        "rust",
    )
    .unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(
        text.contains("Initialized migration into \"migrated\""),
        "{text}"
    );
    assert!(text.contains("Tool snapshot: pinned"), "{text}");
    assert!(text.contains("python -> rust, default"), "{text}");
    assert!(text.contains("exact"), "{text}");
    assert!(text.contains("ata propose"), "{text}");
    assert!(text.contains("ata decide"), "{text}");

    let mut buf = Vec::new();
    write_init(
        &mut buf,
        "migrated",
        &[SourceDefaults {
            source: "python".into(),
            compare: Some(CompareSettings {
                key_order: true,
                messages: false,
                error_native: false,
            }),
            may_differ: Vec::new(),
            policy: None,
        }],
        &[],
        None,
        "rust",
    )
    .unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.contains("Tool snapshot: unpinned"), "{text}");
    assert!(text.contains("python -> rust, tool combination"), "{text}");
    assert!(
        text.contains("key_order=true, messages=false, error_native=false"),
        "{text}"
    );
}

#[test]
fn gate_output_reports_comparison_source_kind_only_and_error_tiers() {
    let only_msg_report = report_with_diffs(vec![vec![Diff {
        path: "after-call:$.result.error.message".into(),
        kind: DiffKind::Message,
        expected: Some("\"old\"".into()),
        actual: Some("\"new\"".into()),
    }]]);
    let mut buf = Vec::new();
    write_gate(
        &mut buf,
        &sample_gate(false, None),
        None,
        None,
        Some(&only_msg_report),
        Some(ComparisonInForce::default()),
        0,
        None,
        None,
        Some(VerificationMode::Default),
        Some(DefaultsProvenance::default()),
        false,
    )
    .unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.contains("mode: default"), "{text}");
    assert!(text.contains("comparison: default exact"), "{text}");
    assert!(text.contains("failing points: 1 message"), "{text}");
    assert!(text.contains("failed only on error messages"), "{text}");

    let mixed_report = report_with_diffs(vec![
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
        ],
        vec![Diff {
            path: "after-call:$.result.error.message".into(),
            kind: DiffKind::Message,
            expected: Some("\"a\"".into()),
            actual: Some("\"b\"".into()),
        }],
    ]);
    let digest = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut buf = Vec::new();
    write_gate(
        &mut buf,
        &sample_gate(false, Some(digest)),
        None,
        None,
        Some(&mixed_report),
        Some(ComparisonInForce {
            settings: CompareSettings {
                key_order: true,
                messages: false,
                error_native: false,
            },
            source: ComparisonSource::Contract,
        }),
        2,
        None,
        None,
        Some(VerificationMode::Strict),
        None,
        true,
    )
    .unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.contains("mode: strict"), "{text}");
    assert!(
        text.contains(&format!(
            "comparison: unit contract {digest}: key_order=true, messages=false, error_native=false, 2 errors checked by kind only"
        )),
        "{text}"
    );
    assert!(
        text.contains("failing points: 1 error-kind, 1 native, 1 message"),
        "{text}"
    );
    assert!(!text.contains("failed only on error messages"), "{text}");

    // When not-run > 0 (e.g. driver timeout or early invocation failure), not-run points
    // are separated from the denominator and labeled explicitly in both gate and confidence.
    let mut gate_buf = Vec::new();
    write_gate(
        &mut gate_buf,
        &sample_gate(false, None),
        None,
        None,
        None,
        Some(ComparisonInForce::default()),
        0,
        Some((0, 0, 1053)),
        None,
        None,
        None,
        false,
    )
    .unwrap();
    let gate_text = String::from_utf8(gate_buf).unwrap();
    assert!(
        gate_text.contains("outputs match: 0/0 (1053 not-run)"),
        "{gate_text}"
    );

    let mut conf_buf = Vec::new();
    let conf = ConfidenceResponse {
        units: vec![ata_types::confidence::ConfidenceSummary {
            version: ata_types::confidence::CONFIDENCE_VERSION.into(),
            unit: "u".into(),
            level: ata_types::confidence::ConfidenceLevel::None,
            gate_passed: Some(false),
            outputs_matched: 2,
            outputs_total: 3,
            outputs_not_run: 4,
            ran_independently: ata_types::confidence::IndependenceVerdict::Unknown,
            independence_evidence: Vec::new(),
            components: None,
        }],
    };
    write_confidence(&mut conf_buf, &conf).unwrap();
    let conf_text = String::from_utf8(conf_buf).unwrap();
    assert!(
        conf_text.contains("outputs match: 2/3 (4 not-run)"),
        "{conf_text}"
    );
}

#[test]
fn compare_output_reports_tool_source_kind_only_and_error_tiers() {
    let report = report_with_diffs(vec![vec![Diff {
        path: "after-call:$.result.error.message".into(),
        kind: DiffKind::Message,
        expected: Some("\"old\"".into()),
        actual: Some("\"new\"".into()),
    }]]);
    let response = CompareResponse {
        target_revision: "t1".into(),
        baseline_digest: Some(
            "sha256:0000000000000000000000000000000000000000000000000000000000000002".into(),
        ),
        contract_digest: None,
        comparison: report,
        comparison_in_force: ComparisonInForce {
            settings: CompareSettings {
                key_order: true,
                messages: false,
                error_native: false,
            },
            source: ComparisonSource::Tool,
        },
        errors_checked_by_kind_only: 1,
    };
    let mut buf = Vec::new();
    write_compare_header(&mut buf, &response).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(
        text.contains(
            "Comparison: tool combination: key_order=true, messages=false, error_native=false, 1 error checked by kind only"
        ),
        "{text}"
    );
    assert!(text.contains("failing points: 1 message"), "{text}");
    assert!(text.contains("failed only on error messages"), "{text}");
}

#[test]
fn gate_next_hint_covers_pass_human_blocks_and_code_mismatch() {
    assert_eq!(gate_next_hint(&sample_gate(true, None)), "ata confidence");

    let with_reason = |reason: &str| {
        let mut gate = sample_gate(false, None);
        gate.reasons = vec![reason.into()];
        gate_next_hint(&gate)
    };
    assert_eq!(
        with_reason("insufficient unspent sealed scenarios"),
        "ata seal calc"
    );
    assert_eq!(
        with_reason("gate policy requires --env separate"),
        "ata gate calc --env separate"
    );
    assert_eq!(
        with_reason(
            "separate gate requires a trusted reproduce event matching the current baseline and original revision"
        ),
        "ata reproduce calc"
    );
    assert_eq!(
        with_reason("historical baseline is unauthenticated; restore or adopt it instead"),
        "ata recover"
    );
    assert_eq!(with_reason("stale original revision"), "ata record calc");
    assert_eq!(
        with_reason("check \"lint\" failed"),
        "ata propose calc --policy <POLICY_FILE> --reason \"...\""
    );
    assert_eq!(
        with_reason("mismatches outside the approved contract"),
        "fix the target, check with ata compare calc, then re-run ata gate calc"
    );
}

#[test]
fn status_next_hint_follows_unit_progress() {
    assert_eq!(status_next_hint(&[]), Some("ata record"));

    let entry = |status| StatusEntry {
        unit: "u".into(),
        source: "original".into(),
        status,
        reasons: Vec::new(),
        unauthenticated_decisions: Vec::new(),
        contract_digest: None,
        policy_digest: None,
    };
    assert_eq!(status_next_hint(&[entry(UnitStatus::NotSupported)]), None);
    assert_eq!(
        status_next_hint(&[entry(UnitStatus::Discovered), entry(UnitStatus::Verified)]),
        Some("ata record")
    );
    assert_eq!(
        status_next_hint(&[entry(UnitStatus::Recorded), entry(UnitStatus::Verified)]),
        Some("ata gate")
    );
    assert_eq!(
        status_next_hint(&[entry(UnitStatus::Verified), entry(UnitStatus::NotSupported)]),
        Some("ata confidence")
    );
}
