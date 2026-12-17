//! Canonical digest vectors for typed boundaries (ADR-015, ADR-016, ADR-020 and ADR-021).

use ata_types::contract::Contract;
use ata_types::json::DecodeError;
use ata_types::json::{canonical_json, digest, parse_strict};
use ata_types::scenario::{PointObservation, Scenario};

fn canonical(format: &str, input: &str) -> Result<(String, String), DecodeError> {
    let json = parse_strict(input)?;
    let text = match format {
        "body" => {
            let scenario = Scenario::from_body(json)?;
            return Ok((
                canonical_json(&scenario.body).unwrap(),
                scenario.scenario_id,
            ));
        }
        "observation" => PointObservation::from_json(&json, true)?.take_received_canonical()?,
        "contract" => {
            let contract = Contract::from_json(&json)?;
            return Ok((
                contract.to_canonical().to_owned(),
                contract.digest().unwrap(),
            ));
        }
        _ => panic!("unknown digest fixture format {format}"),
    };
    let address = digest(&text);
    Ok((text, address))
}

#[test]
fn digest_cases() {
    let fixture = parse_strict(include_str!("../../../../conformance/digest/cases.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let format = case["format"].as_str().unwrap();
        let result = canonical(format, case["input"].as_str().unwrap());
        if case["valid"] == false {
            assert!(result.is_err(), "{name}: accepted {result:?}");
        } else {
            let (text, address) = result.unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!(text, case["canonical"], "{name}: canonical text");
            assert_eq!(address, case["digest"], "{name}: digest");
            assert_eq!(
                canonical(format, &text).unwrap(),
                (text, address),
                "{name}: reread"
            );
        }
    }
}

#[test]
fn invalid_step_value_reports_its_position() {
    let body = parse_strict(
        r#"{"steps":[{"action":"call","input":{"$int":"5"}},{"action":"call","input":{"$int":"x"}}],"points":{"p":{"after_step":1,"components":["result"]}}}"#,
    )
    .unwrap();
    let err = Scenario::from_body(body).unwrap_err();
    assert!(err.path.starts_with("$.body.steps[1].input"), "{err}");
}
