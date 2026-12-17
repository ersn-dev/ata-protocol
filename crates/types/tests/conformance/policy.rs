//! Normative ADR-029 gate policy conformance vectors against `schemas/policy.schema.json`
//! and `ata_types::policy::GatePolicy`.

use ata_types::json::parse_strict;
use ata_types::policy::GatePolicy;
use serde_json::Value as Json;

const CASES: &str = include_str!("../../../../conformance/policy/cases.json");
const SCHEMA: &str = include_str!("../../../../schemas/policy.schema.json");

#[test]
fn policy_conformance_cases() {
    let schema =
        jsonschema::validator_for(&parse_strict(SCHEMA).unwrap()).expect("policy schema compiles");
    let fixture = parse_strict(CASES).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(
        !cases.is_empty(),
        "policy conformance cases must not be empty"
    );

    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = case["input"].as_str().unwrap();
        // The schema gets the parsed object even if the text has duplicate member names.
        let json = serde_json::from_str::<Json>(text).unwrap();
        assert_eq!(
            schema.is_valid(&json),
            case["rejected_by"] != "schema",
            "{name}: document schema"
        );
        let parsed = GatePolicy::parse(text);
        if case["valid"] == false {
            assert!(parsed.is_err(), "{name}: reader accepted invalid policy");
            continue;
        }
        let policy = parsed.unwrap_or_else(|err| panic!("{name}: {err}"));
        let canonical = policy.to_canonical();
        assert_eq!(
            canonical,
            case["canonical"].as_str().unwrap(),
            "{name}: canonical document"
        );
        assert_eq!(
            policy.digest().as_deref(),
            case["digest"].as_str(),
            "{name}: digest"
        );
        let reread = GatePolicy::parse(canonical).unwrap();
        assert_eq!(
            reread.to_canonical(),
            canonical,
            "{name}: canonical round trip"
        );
        assert_eq!(
            reread.digest(),
            policy.digest(),
            "{name}: digest round trip"
        );
    }
}
