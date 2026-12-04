//! Runs the language-independent ADR-020 cases against the comparator interface.

use ata_compare::BuiltinComparator;
use ata_types::compare::{
    Acceptance, CaseReport, Comparator, CompareReport, CompareRequest, Diff, DiffKind, Status,
};
use ata_types::json::parse_strict;
use ata_types::trace::{Observation, Observed, Trace};

#[test]
fn builtin_satisfies_comparator_contract() {
    comparator_contract(&BuiltinComparator);
}

fn comparator_contract(comparator: &dyn Comparator) {
    let mut fixture = parse_strict(include_str!("../../../conformance/compare/cases.json"))
        .expect("fixture is JSON");
    for case in fixture["cases"].as_array_mut().expect("case list") {
        let trace: Trace = case["trace"]
            .as_str()
            .expect("trace text")
            .parse()
            .expect("valid trace");
        let observed = case["observed"]
            .as_array_mut()
            .expect("observations")
            .iter_mut()
            .map(|entry| {
                let id = entry
                    .as_object_mut()
                    .expect("observation object")
                    .remove("case_id")
                    .expect("case id");
                let observation = Observation::from_json(entry, &trace.header.observes)
                    .expect("valid observation");
                Observed {
                    case_id: id.as_str().expect("observation case id").to_owned(),
                    observation,
                }
            })
            .collect();
        let accepted = case["accepted"]
            .as_array()
            .expect("acceptance list")
            .iter()
            .map(|acceptance| Acceptance {
                case_id: acceptance["case_id"]
                    .as_str()
                    .expect("approved case id")
                    .to_owned(),
                observation_digest: acceptance["observation_digest"]
                    .as_str()
                    .expect("approved digest")
                    .to_owned(),
            })
            .collect();
        let expected = &case["expected"];
        let cases = expected["cases"]
            .as_array()
            .expect("case reports")
            .iter()
            .map(|case| {
                let status = match case["status"].as_str().expect("status") {
                    "match" => Status::Match,
                    "mismatch" => Status::Mismatch,
                    "accepted" => Status::Accepted,
                    status => panic!("unknown status {status}"),
                };
                let diffs = case["diffs"]
                    .as_array()
                    .expect("diffs")
                    .iter()
                    .map(|diff| {
                        let kind = match diff["kind"].as_str().expect("diff kind") {
                            "type" => DiffKind::Type,
                            "value" => DiffKind::Value,
                            "missing" => DiffKind::Missing,
                            "extra" => DiffKind::Extra,
                            "length" => DiffKind::Length,
                            "error_kind" => DiffKind::ErrorKind,
                            "message" => DiffKind::Message,
                            kind => panic!("unknown diff kind {kind}"),
                        };
                        Diff {
                            kind,
                            path: diff["path"].as_str().expect("diff path").to_owned(),
                            expected: diff
                                .get("expected")
                                .map(|text| text.as_str().expect("expected text").to_owned()),
                            actual: diff
                                .get("actual")
                                .map(|text| text.as_str().expect("actual text").to_owned()),
                        }
                    })
                    .collect();
                CaseReport {
                    case_id: case["case_id"].as_str().expect("report case id").to_owned(),
                    status,
                    diffs,
                }
            })
            .collect();
        let ids = |name: &str| {
            expected[name]
                .as_array()
                .expect("case ids")
                .iter()
                .map(|id| id.as_str().expect("case id").to_owned())
                .collect()
        };
        let expected = CompareReport {
            cases,
            unexpected: ids("unexpected"),
            stale_accepts: ids("stale_accepts"),
        };
        let actual = comparator.compare(CompareRequest {
            trace,
            observed,
            accepted,
        });
        assert_eq!(actual, expected, "{}", case["name"]);
    }
}

#[test]
fn comparison_retains_differences_at_the_nesting_floor() {
    let depth = 1019;
    let open = "[".repeat(depth);
    let close = "]".repeat(depth);
    let trace: Trace = format!(
        "{{\"schema\":\"urn:ata-protocol:schema:trace:0\",\"unit\":\"unit\",\"source\":{{\"lang\":\"fixture\",\"revision\":\"one\"}},\"compare\":{{\"key_order\":false,\"messages\":false}},\"observes\":[]}}\n{{\"args\":[],\"result\":{{\"ok\":{open}1{close}}}}}\n"
    ).parse().expect("valid deep trace");
    let json = parse_strict(&format!("{{\"result\":{{\"ok\":{open}2{close}}}}}"))
        .expect("valid deep JSON");
    let actual = Observation::from_json(&json, &[]).expect("valid deep observation");
    let case_id = trace.cases[0].case_id();
    let report = BuiltinComparator.compare(CompareRequest {
        trace,
        observed: vec![Observed {
            case_id,
            observation: actual,
        }],
        accepted: Vec::new(),
    });
    assert_eq!(report.cases[0].status, Status::Mismatch);
    assert_eq!(
        report.cases[0].diffs,
        [Diff {
            path: format!("$.result.ok{}", "[0]".repeat(depth)),
            kind: DiffKind::Value,
            expected: Some("1".to_owned()),
            actual: Some("2".to_owned()),
        }]
    );
}
