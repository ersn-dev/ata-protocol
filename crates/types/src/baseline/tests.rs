use super::*;

#[test]
fn baseline_set_rejects_empty_unit() {
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call"}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();
    let raw = json!({
        "observations": [{
            "observation": {"result": {"ok": 1}},
            "point": "after-call",
            "scenario_id": scenario.scenario_id,
        }],
        "revision": "r1",
        "scenarios": [scenario.to_json()],
        "schema": SCHEMA,
        "unit": "",
    });
    let canonical = json::canonical_json(&raw).unwrap();
    let err = canonical.parse::<BaselineSet>().unwrap_err();
    assert_eq!(err.path, "$.unit");
}
