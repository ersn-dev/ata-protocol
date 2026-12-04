//! Runs the ADR-016 vectors against the reader, canonical writer, digests, and line schema.

use ata_types::json::{canonical_json, parse_strict};
use ata_types::trace::{Observation, Trace};
use ata_types::value::Value;
use serde::Deserialize as _;
use serde_json::Value as Json;

const CASES: &str = include_str!("../../../conformance/trace/cases.json");
const TRACE_SCHEMA: &str = include_str!("../../../schemas/trace.schema.json");
const VALUE_SCHEMA: &str = include_str!("../../../schemas/value.schema.json");
const COMMON_SCHEMA: &str = include_str!("../../../schemas/common.schema.json");

fn schema_json(text: &str) -> Json {
    // Validation gets only the parsed shape. It cannot see duplicate names or line framing.
    let mut de = serde_json::Deserializer::from_str(text);
    de.disable_recursion_limit();
    let value = Json::deserialize(&mut de).expect("fixture line is JSON");
    de.end().expect("fixture line has a single root");
    value
}

#[test]
fn trace_cases() {
    let registry = jsonschema::Registry::new()
        .add("urn:ata-protocol:schema:value:0", schema_json(VALUE_SCHEMA))
        .expect("value schema has a valid resource URI")
        .add(
            "urn:ata-protocol:schema:common:0",
            schema_json(COMMON_SCHEMA),
        )
        .expect("common schema has a valid resource URI")
        .prepare()
        .expect("value schema resource resolves");
    let schema = jsonschema::options()
        .with_registry(&registry)
        .build(&schema_json(TRACE_SCHEMA))
        .expect("trace schema compiles");
    let fixtures = schema_json(CASES);
    for fixture in fixtures["cases"].as_array().unwrap() {
        let name = fixture["name"].as_str().unwrap();
        let text = fixture["input"].as_str().unwrap();
        let schema_valid = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .all(|line| schema.is_valid(&schema_json(line)));
        assert_eq!(
            schema_valid,
            fixture["rejected_by"] != "schema",
            "{name}: line schema"
        );
        let parsed = text.parse::<Trace>();
        if fixture["valid"] == false {
            assert!(parsed.is_err(), "{name}: reader accepted an invalid trace");
            continue;
        }
        let trace = parsed.unwrap_or_else(|err| panic!("{name}: {err}"));
        let canonical = trace.to_canonical();
        assert_eq!(
            canonical,
            fixture["canonical"].as_str().unwrap(),
            "{name}: canonical trace"
        );
        assert_eq!(
            trace.trace_hash(),
            fixture["trace_hash"].as_str().unwrap(),
            "{name}: trace hash"
        );
        assert_eq!(
            trace.cases.len(),
            fixture["case_ids"].as_array().unwrap().len(),
            "{name}: case count"
        );
        for (index, case) in trace.cases.iter().enumerate() {
            assert_eq!(
                case.case_id(),
                fixture["case_ids"][index].as_str().unwrap(),
                "{name}: case id {index}"
            );
            let obs = &case.observation;
            let expected = fixture["observation_digests"][index].as_str().unwrap();
            assert_eq!(obs.digest(), expected, "{name}: observation digest {index}");
            let json = obs.to_json();
            assert!(
                !json.as_object().unwrap().contains_key("args"),
                "{name}: observation leaked input args"
            );
            let roundtrip = Observation::from_json(&json, &trace.header.observes).unwrap();
            assert_eq!(
                roundtrip.digest(),
                expected,
                "{name}: observation JSON round trip {index}"
            );
            assert_eq!(
                ata_types::json::digest(canonical_json(&json).unwrap()),
                expected,
                "{name}: observation JSON envelope {index}"
            );
        }
        assert_eq!(
            canonical.parse::<Trace>().unwrap().to_canonical(),
            canonical,
            "{name}: canonical trace round trip"
        );
    }
}

#[test]
fn strict_json_preserves_number_tokens_and_treats_marker_objects_as_objects() {
    let json = parse_strict(r#"[-0, 3.0, 3E+0, {"$serde_json::private::Number":"5"}]"#).unwrap();
    assert_eq!(json[0].as_number().unwrap().as_str(), "-0");
    assert_eq!(json[1].as_number().unwrap().as_str(), "3.0");
    assert_eq!(json[2].as_number().unwrap().as_str(), "3E+0");
    assert_eq!(json[3]["$serde_json::private::Number"], "5");
    assert!(parse_strict(r#"{"x": [{"key": 1, "\u006bey": 2}]}"#).is_err());
    for text in [
        "01",
        "1.",
        "1e+",
        "[0,]",
        "{\"a\":1,}",
        "true false",
        "\u{a0}null",
    ] {
        assert!(
            parse_strict(text).is_err(),
            "accepted invalid JSON {text:?}"
        );
    }
}

#[test]
fn canonical_value_omits_native_notes_but_preserves_opaque_payloads() {
    let input = r#"{"$list":[{"$map":[[{"$int":"1","native":"i64"},{"$x-user":{"native":"payload"},"native":"wrapper"}]]}],"native":"sequence"}"#;
    let value: Value = input.parse().unwrap();
    assert_eq!(
        value.to_canonical_without_native(),
        r#"[{"$map":[[1,{"$x-user":{"native":"payload"}}]]}]"#
    );
    let roundtrip = Value::from_json(&value.to_json()).unwrap();
    assert_eq!(roundtrip.to_canonical(), input);
}

#[test]
fn reserved_envelope_depth_does_not_change_standalone_value_limit() {
    let depth = ata_types::value::MAX_DEPTH + ata_types::json::ENVELOPE_HEADROOM;
    let text = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
    let json = parse_strict(&text).unwrap();
    let mut json = &json;
    for _ in 0..depth {
        json = &json.as_array().unwrap()[0];
    }
    assert_eq!(json, &Json::from(0));
    let err = text.parse::<Value>().unwrap_err();
    assert!(err.reason.contains("levels deep"), "{err}");
}
