//! Runs the ADR-017 vectors against the reader, canonical writer, and document schema.

use ata_types::idl::{Idl, TypeKind, Unit};
use ata_types::json::parse_strict;
use serde_json::Value as Json;

const CASES: &str = include_str!("../../../../conformance/idl/cases.json");
const SCHEMA: &str = include_str!("../../../../schemas/idl.schema.json");

#[test]
fn idl_cases() {
    let schema =
        jsonschema::validator_for(&parse_strict(SCHEMA).unwrap()).expect("IDL schema compiles");
    let fixtures = parse_strict(CASES).unwrap();
    for fixture in fixtures["cases"].as_array().unwrap() {
        let name = fixture["name"].as_str().unwrap();
        let text = fixture["input"].as_str().unwrap();
        // The schema gets the parsed object even if the text has duplicate member names.
        let json = serde_json::from_str::<Json>(text).unwrap();
        assert_eq!(
            schema.is_valid(&json),
            fixture["rejected_by"] != "schema",
            "{name}: document schema"
        );
        let parsed = text.parse::<Idl>();
        if fixture["valid"] == false {
            assert!(parsed.is_err(), "{name}: reader accepted an invalid IDL");
            continue;
        }
        let idl = parsed.unwrap_or_else(|err| panic!("{name}: {err}"));
        let canonical = idl.to_canonical();
        assert_eq!(
            canonical,
            fixture["canonical"].as_str().unwrap(),
            "{name}: canonical document"
        );
        assert_eq!(
            idl.units.len(),
            fixture["canonical_units"].as_array().unwrap().len(),
            "{name}: unit count"
        );
        for (i, unit) in idl.units.iter().enumerate() {
            let expected = fixture["canonical_units"][i].as_str().unwrap();
            assert_eq!(unit.canonical, expected, "{name}: canonical unit {i}");
            let standalone = Unit::from_json(&parse_strict(expected).unwrap()).unwrap();
            assert_eq!(standalone.id, unit.id, "{name}: standalone unit id {i}");
            assert_eq!(
                standalone.returns, unit.returns,
                "{name}: standalone return type {i}"
            );
        }
        assert_eq!(
            canonical.parse::<Idl>().unwrap().to_canonical(),
            canonical,
            "{name}: canonical document round trip"
        );
    }
}

#[test]
fn idl_keeps_exact_width_and_ordered_positional_types() {
    let text = r#"{
        "schema":"urn:ata-protocol:schema:idl:0",
        "units":[{"id":"f","kind":"function","params":[
            {"name":"z","type":{"type":"int","bits":4.294967295E9,"signed":false}},
            {"name":"a","type":{"type":"list","len":12e-1,"items":{"type":"null"}}}
        ],"returns":{"type":"unknown"}}]
    }"#;
    assert!(
        text.parse::<Idl>().is_err(),
        "a fractional length is invalid"
    );
    let idl = text.replace("12e-1", "1.2e1").parse::<Idl>().unwrap();
    let unit = &idl.units[0];
    assert_eq!(unit.params[0].name, "z");
    assert_eq!(
        unit.params[0].ty.kind,
        TypeKind::Int {
            bits: Some(u32::MAX),
            signed: false
        }
    );
    assert_eq!(unit.params[1].name, "a");
    assert!(matches!(
        unit.params[1].ty.kind,
        TypeKind::List { len: Some(12), .. }
    ));
    assert_eq!(unit.returns.kind, TypeKind::Unknown);
}

#[test]
fn idl_accepts_recursive_types_at_the_depth_floor() {
    let depth = ata_types::json::MAX_DEPTH - 4;
    let text = format!(
        r#"{{"schema":"urn:ata-protocol:schema:idl:0","units":[{{"id":"f","kind":"function","params":[],"returns":{}{{"type":"null"}}{}}}]}}"#,
        r#"{"type":"list","items":"#.repeat(depth),
        "}".repeat(depth),
    );
    let idl = text.parse::<Idl>().unwrap();
    let mut ty = &idl.units[0].returns;
    for _ in 0..depth {
        let TypeKind::List { items, len: None } = &ty.kind else {
            panic!("expected a list")
        };
        ty = items;
    }
    assert_eq!(ty.kind, TypeKind::Null);
}
