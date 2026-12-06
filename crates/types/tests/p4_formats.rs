//! Reader and schema agreement for the P4 formats (scenario, contract), including the
//! negative cases from the P4 review.

use ata_types::contract::{Contract, Path, Segment};
use ata_types::json::{parse_strict, serde_json::Value as Json, serde_json::json};
use ata_types::scenario::Scenario;

fn validator(name: &str, text: &str) -> jsonschema::Validator {
    let schema = |text: &str| parse_strict(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "urn:ata-protocol:schema:value:0",
            schema(include_str!("../../../schemas/value.schema.json")),
        )
        .unwrap()
        .add(
            "urn:ata-protocol:schema:scenario:0",
            schema(include_str!("../../../schemas/scenario.schema.json")),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&schema(text))
        .unwrap_or_else(|err| panic!("{name}: {err}"))
}

fn body() -> Json {
    json!({"steps": [{"action": "call"}], "points": {"p": {"after_step": 0, "components": ["result"]}}})
}

fn record(provenance: Json) -> Json {
    let scenario = Scenario::from_body(body()).unwrap();
    json!({
        "schema": "urn:ata-protocol:schema:scenario:0",
        "scenario_id": scenario.scenario_id,
        "body": body(),
        "provenance": provenance,
    })
}

#[test]
fn provenance_records_are_validated_by_reader_and_schema() {
    let schema = validator(
        "scenario",
        include_str!("../../../schemas/scenario.schema.json"),
    );
    let digest = format!("sha256:{}", "a".repeat(64));
    let good =
        record(json!([{"producer": {"name": "gen", "version": "1", "digest": digest}, "seed": 7}]));
    assert!(Scenario::from_json(&good).is_ok());
    assert!(schema.is_valid(&good));
    for bad in [
        json!([null]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": "x"}, "seed": null}]),
        json!([{"producer": {"name": "gen", "version": "", "digest": digest}, "seed": null}]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": digest}, "seed": -1}]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": digest}}]),
    ] {
        let instance = record(bad.clone());
        assert!(
            Scenario::from_json(&instance).is_err(),
            "reader accepted {bad}"
        );
        assert!(!schema.is_valid(&instance), "schema accepted {bad}");
    }
}

fn contract(rule: Json) -> Json {
    json!({
        "schema": "urn:ata-protocol:schema:contract:0", "scope": "u", "version": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {"r": rule},
    })
}

#[test]
fn contract_metadata_names_follow_the_shared_pattern() {
    let schema = validator(
        "contract",
        include_str!("../../../schemas/contract.schema.json"),
    );
    let rule = |extra: Json| {
        let mut rule = json!({"category": "out-of-scope", "selector": {"path": "p:$.result"}});
        rule.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        rule
    };
    let ok = contract(rule(json!({"x-note": "fine"})));
    assert!(Contract::from_json(&ok).is_ok());
    assert!(schema.is_valid(&ok));
    for bad in [
        contract(rule(json!({"x-": 1}))),
        contract(rule(json!({"x-Upper": 1}))),
        contract(json!({"category": "out-of-scope", "selector": {"path": "p:$.result", "x-": 1}})),
        {
            let mut c = contract(rule(json!({})));
            c["x-"] = json!(1);
            c
        },
    ] {
        assert!(Contract::from_json(&bad).is_err(), "reader accepted {bad}");
        assert!(!schema.is_valid(&bad), "schema accepted {bad}");
    }
}

#[test]
fn compound_map_keys_have_canonical_selector_paths() {
    // The comparator emits `{[1]}` for a list key; the shared parser must accept it.
    for text in [
        "p:$.result.ok{[1]}",
        r#"p:$.result.ok{{"$map":[["a",1]]}}"#,
        r#"p:$.x-data{"k"}[0]"#,
    ] {
        let path = Path::parse(text).unwrap_or_else(|err| panic!("{text}: {err}"));
        assert_eq!(path.render(), text);
    }
    assert_eq!(
        Path::parse("p:$.result.ok{[1]}").unwrap().segments,
        [
            Segment::Component("result".into()),
            Segment::Ok,
            Segment::Key("[1]".into())
        ]
    );
    for text in [
        "p:$.result.ok{[ 1]}",
        r#"p:$.result.ok{{"$string":"k","native":"char"}}"#,
        "p:$.result.ok{1",
    ] {
        assert!(Path::parse(text).is_err(), "{text}");
    }
}

#[test]
fn deeply_nested_map_keys_round_trip_with_following_segments() {
    let key = format!("{}{}", "[".repeat(130), r#""}""#);
    let text = format!("p:$.result.ok{{{key}{}}}[0]", "]".repeat(130));
    assert_eq!(Path::parse(&text).unwrap().render(), text);
    assert!(Path::parse(r#"p:$.result.ok{{"$bytes":"","$bytes":""}}"#).is_err());
}

#[test]
fn an_absent_error_message_is_not_an_assertable_location() {
    let scenario = Scenario::from_body(body()).unwrap();
    let rule = |expected: Json| {
        contract(json!({
            "category": "must-change",
            "selector": {"scenario": scenario.scenario_id, "path": "p:$.result.error.message"},
            "expected": expected,
        }))
    };
    assert!(Contract::from_json(&rule(json!({"result": {"error": {"kind": "error"}}}))).is_err());
    assert!(
        Contract::from_json(&rule(
            json!({"result": {"error": {"kind": "error", "message": ""}}})
        ))
        .is_ok()
    );
}
