//! Reader and schema agreement for the scenario and contract formats, including the
//! negative cases.

use ata_types::contract::{Contract, Path, Segment};
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
};
use ata_types::scenario::{PointObservation, Scenario};
use ata_types::state::{SnapshotFileEntry, TOOL_SNAPSHOT_SCHEMA, ToolSnapshot};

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
    let good = record(json!([
        {"producer": {"name": "gen", "version": "1", "digest": digest}, "seed": 7.0}
    ]));
    assert!(Scenario::from_json(&good).is_ok());
    assert!(schema.is_valid(&good));
    for bad in [
        json!([null]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": "x"}, "seed": null}]),
        json!([{"producer": {"name": "gen", "version": "", "digest": digest}, "seed": null}]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": digest}, "seed": -1}]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": digest}}]),
        json!([{"producer": {"name": "gen", "version": "1", "digest": digest}, "seed": 7.5}]),
    ] {
        let instance = record(bad.clone());
        assert!(
            Scenario::from_json(&instance).is_err(),
            "reader accepted {bad}"
        );
        assert!(!schema.is_valid(&instance), "schema accepted {bad}");
    }
}

#[test]
fn point_observation_reader_and_schema_agree_and_preserve_received_evidence() {
    let schema = validator(
        "scenario",
        include_str!("../../../schemas/scenario.schema.json"),
    );
    let body = body();
    let mut row = json!({
        "schema": "urn:ata-protocol:schema:scenario:0",
        "scenario_id": digest(canonical_json(&body).unwrap()),
        "point": "p",
        "x-origin": "driver",
        "observation": {"result": {"ok": 2}, "args_after": [1], "stdout": {"$bytes": ""}}
    });
    assert!(schema.is_valid(&row));
    let mut record = PointObservation::from_json(&row, true).unwrap();
    assert_eq!(
        record.take_received_canonical().unwrap(),
        canonical_json(&row).unwrap()
    );
    assert_eq!(record.observation.to_json(), row["observation"]);
    for bad in [
        json!({"args":[1],"result":{"ok":2}}),
        json!({"result":{"ok":2,"error":{"kind":"error"}}}),
        json!({"result":{}}),
        json!({"result":{"error":{"message":"failed"}}}),
        json!({"result":{"error":{"kind":"error","message":null}}}),
        json!({"result":{"error":{"kind":"error","native":7}}}),
        json!({"result":{"error":{"kind":"TypeError"}}}),
        json!({"stdout":{"$bytes":"!"}}),
        json!({"x-":null}),
    ] {
        row["observation"] = bad;
        assert!(PointObservation::from_json(&row, true).is_err(), "{row}");
        assert!(!schema.is_valid(&row), "{row}");
    }
}

fn contract(rule: Json) -> Json {
    json!({
        "schema": "urn:ata-protocol:schema:contract:1", "unit": "u", "revision": 1,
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
        let mut rule = json!({"category": "excluded", "selector": {"path": "p:$.result"}});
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
        contract(json!({"category": "excluded", "selector": {"path": "p:$.result", "x-": 1}})),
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

#[test]
fn agent_context_conformance_cases_match_schema() {
    let schema = validator(
        "agent-context",
        include_str!("../../../schemas/agent-context.schema.json"),
    );
    let fixture = parse_strict(include_str!(
        "../../../conformance/agent-context/cases.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let envelope = &case["envelope"];
        assert!(
            schema.is_valid(envelope),
            "{name}: schema rejected envelope"
        );
        let canonical = canonical_json(envelope).unwrap();
        assert_eq!(canonical, case["canonical"], "{name}: canonical");
        assert_eq!(digest(&canonical), case["digest"], "{name}: digest");
    }
}

#[test]
fn tool_snapshot_reader_and_schema_agree() {
    let schema = validator(
        "tool-snapshot",
        include_str!("../../../schemas/tool-snapshot.schema.json"),
    );
    let d1 = format!("sha256:{}", "a".repeat(64));
    let d2 = format!("sha256:{}", "b".repeat(64));
    let d3 = format!("sha256:{}", "c".repeat(64));
    let snapshot = ToolSnapshot {
        schema: TOOL_SNAPSHOT_SCHEMA.into(),
        manifest: d1.clone(),
        files: vec![
            SnapshotFileEntry {
                path: "../shared/driver.py".into(),
                digest: d2.clone(),
                executable: true,
            },
            SnapshotFileEntry {
                path: ".hidden/config.json".into(),
                digest: d3.clone(),
                executable: false,
            },
            SnapshotFileEntry {
                path: "bin/run.sh".into(),
                digest: d2.clone(),
                executable: true,
            },
        ],
    };
    let canonical = snapshot.to_canonical();
    let value = parse_strict(&canonical).unwrap();
    assert!(schema.is_valid(&value), "schema rejected valid snapshot");
    assert_eq!(canonical.parse::<ToolSnapshot>().unwrap(), snapshot);

    let empty_files = json!({
        "schema": TOOL_SNAPSHOT_SCHEMA,
        "manifest": d1,
        "files": []
    });
    assert!(schema.is_valid(&empty_files));
    assert!(
        canonical_json(&empty_files)
            .unwrap()
            .parse::<ToolSnapshot>()
            .is_ok()
    );

    for bad in [
        json!({"schema": "urn:ata-protocol:schema:tool-snapshot:1", "manifest": d1, "files": []}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": "sha256:short", "files": []}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [], "extra": true}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": ".", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "./a.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a/./b.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a/.", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "/a.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a/", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a//b.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a\\b.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "C:a.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a\0b.py", "digest": d2, "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a.py", "digest": "bad", "executable": false}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a.py", "digest": d2}]}),
        json!({"schema": TOOL_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a.py", "digest": d2, "executable": false, "extra": 1}]}),
    ] {
        let text = canonical_json(&bad).unwrap();
        assert!(
            text.parse::<ToolSnapshot>().is_err(),
            "reader accepted {bad}"
        );
        assert!(!schema.is_valid(&bad), "schema accepted {bad}");
    }

    let unsorted = json!({
        "schema": TOOL_SNAPSHOT_SCHEMA,
        "manifest": d1,
        "files": [
            {"path": "b.py", "digest": d2, "executable": false},
            {"path": "a.py", "digest": d3, "executable": false}
        ]
    });
    assert!(
        canonical_json(&unsorted)
            .unwrap()
            .parse::<ToolSnapshot>()
            .is_err()
    );
}
