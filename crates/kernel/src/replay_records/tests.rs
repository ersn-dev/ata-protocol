use super::validate_replay_records;
use ata_types::json::{canonical_json, serde_json::json};

#[test]
fn validate_replay_records_rejects_foreign_schema() {
    let sid = format!("sha256:{}", "0".repeat(64));
    let valid_with_schema = canonical_json(&json!([{
        "schema": ata_types::scenario::SCHEMA,
        "scenario_id": sid,
        "point": "after-call",
        "observation": {"result": {"ok": 1}}
    }]))
    .unwrap();
    validate_replay_records(&valid_with_schema).unwrap();

    let valid_without_schema = canonical_json(&json!([{
        "scenario_id": sid,
        "point": "after-call",
        "observation": {"result": {"ok": 1}}
    }]))
    .unwrap();
    validate_replay_records(&valid_without_schema).unwrap();

    let foreign = canonical_json(&json!([{
        "schema": "urn:ata-protocol:schema:scenario:foreign-0",
        "scenario_id": sid,
        "point": "after-call",
        "observation": {"result": {"ok": 1}}
    }]))
    .unwrap();
    let err = validate_replay_records(&foreign).unwrap_err();
    assert!(err.contains("schema"), "{err}");
}
