//! Runs the language-independent ADR-020 point-keyed cases against the comparator interface.

use ata_compare::BuiltinComparator;
use ata_types::baseline::BaselineSet;
use ata_types::compare::{Comparator, CompareRequest, DiffKind, Status, diff_json};
use ata_types::contract::Contract;
use ata_types::json::{parse_strict, serde_json::Value, serde_json::json};
use ata_types::scenario::{ExecutionReply, Failure, Observation, PointObservation, Scenario};

#[test]
fn builtin_satisfies_comparator_contract() {
    comparator_contract(&BuiltinComparator);
}

fn records(list: &Value, standalone: bool) -> Vec<PointObservation> {
    list.as_array()
        .expect("record list")
        .iter()
        .map(|record| PointObservation::from_json(record, standalone).expect("valid record"))
        .collect()
}

fn comparator_contract(comparator: &dyn Comparator) {
    let fixture = parse_strict(include_str!("../../../conformance/compare/cases.json"))
        .expect("fixture is JSON");
    for case in fixture["cases"].as_array().expect("case list") {
        let name = case["name"].as_str().expect("name");
        let scenarios = case["scenarios"]
            .as_array()
            .expect("scenarios")
            .iter()
            .map(|s| Scenario::from_json(s).expect("valid scenario"))
            .collect();
        // The fixture's gated scope is the contract's scope; revisions are not comparison inputs.
        let scope = case["contract"]["scope"].as_str().expect("contract scope");
        let baseline = BaselineSet::build(
            scope.into(),
            "r".into(),
            scenarios,
            ExecutionReply {
                observations: records(&case["baseline"], false),
                failures: Vec::new(),
            },
        )
        .expect("valid baseline");
        let contract = Contract::from_json(&case["contract"]).expect("valid contract");
        let reply = (!case["reply"].is_null()).then(|| ExecutionReply {
            observations: records(&case["reply"]["observations"], true),
            failures: case["reply"]["failures"]
                .as_array()
                .expect("failures")
                .iter()
                .map(|f| Failure {
                    scenario_id: f["scenario_id"].as_str().unwrap().to_owned(),
                    reason: f["reason"].as_str().unwrap().to_owned(),
                })
                .collect(),
        });
        let report = comparator.compare(CompareRequest {
            plan: baseline.plan(),
            contract,
            reply,
        });
        let points: Vec<Value> = report
            .points
            .iter()
            .map(|point| {
                let outcomes: Vec<Value> = point
                    .outcomes
                    .iter()
                    .map(|o| {
                        let mut entry =
                            json!({"category": o.category.as_str(), "status": o.status.as_str()});
                        if let Some(id) = &o.rule_id {
                            entry["rule_id"] = json!(id);
                        }
                        if let Some(path) = &o.path {
                            entry["path"] = json!(path);
                        }
                        if !o.differences.is_empty() {
                            entry["differences"] =
                                Value::Array(o.differences.iter().map(diff_json).collect());
                        }
                        entry
                    })
                    .collect();
                json!({"scenario_id": point.scenario_id, "point": point.point, "outcomes": outcomes})
            })
            .collect();
        let unexpected: Vec<Value> = report
            .unexpected
            .iter()
            .map(|u| json!({"scenario_id": u.scenario_id, "point": u.point, "kind": u.kind.as_str()}))
            .collect();
        let actual = json!({
            "points": points,
            "unexpected": unexpected,
            "unapplied": report.to_json()["unapplied"],
            "warnings": report.warnings.len(),
        });
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn comparison_retains_differences_at_the_nesting_floor() {
    let depth = 1019;
    let open = "[".repeat(depth);
    let close = "]".repeat(depth);
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call"}],
        "points": {"p": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let observation = |n: u8| {
        Observation::from_json(
            &parse_strict(&format!("{{\"result\":{{\"ok\":{open}{n}{close}}}}}")).unwrap(),
        )
        .unwrap()
    };
    let record =
        |n| PointObservation::new(scenario.scenario_id.clone(), "p".into(), observation(n));
    let baseline = BaselineSet::build(
        "unit".into(),
        "r".into(),
        vec![scenario.clone()],
        ExecutionReply {
            observations: vec![record(1)],
            failures: Vec::new(),
        },
    )
    .unwrap();
    let report = BuiltinComparator.compare(CompareRequest {
        plan: baseline.plan(),
        contract: Contract::implicit("unit"),
        reply: Some(ExecutionReply {
            observations: vec![record(2)],
            failures: Vec::new(),
        }),
    });
    let outcome = &report.points[0].outcomes[0];
    assert_eq!(outcome.status, Status::Mismatch);
    assert_eq!(outcome.differences.len(), 1);
    assert_eq!(
        outcome.differences[0].path,
        format!("p:$.result.ok{}", "[0]".repeat(depth))
    );
    assert_eq!(outcome.differences[0].kind, DiffKind::Value);
}
