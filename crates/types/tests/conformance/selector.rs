//! Portable selector vectors (ADR-020).

use ata_types::contract::{Path, Segment, select};
use ata_types::json::{parse_strict, serde_json::json};
use ata_types::scenario::Observation;

#[test]
fn selector_cases() {
    let fixture =
        parse_strict(include_str!("../../../../conformance/selector/cases.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let result = Path::parse(input);
        if case["valid"] == false {
            assert!(result.is_err(), "{name}: accepted {result:?}");
        } else {
            let path = result.unwrap_or_else(|err| panic!("{name}: {err}"));
            let segments: Vec<_> = path
                .segments
                .iter()
                .map(|segment| match segment {
                    Segment::Component(name) => json!({"component": name}),
                    Segment::Ok => json!({"member": "ok"}),
                    Segment::Error => json!({"member": "error"}),
                    Segment::Kind => json!({"member": "kind"}),
                    Segment::Native => json!({"member": "native"}),
                    Segment::Message => json!({"member": "message"}),
                    Segment::Index(n) => json!({"index": n}),
                    Segment::Key(text) => json!({"key": text}),
                })
                .collect();
            assert_eq!(&segments, case["segments"].as_array().unwrap(), "{name}");
            assert_eq!(path.render(), input, "{name}: render");
        }
    }
}

#[test]
fn an_index_above_32_bits_does_not_wrap_to_an_existing_element() {
    let observation = Observation::from_json(&json!({"result": {"ok": [1]}})).unwrap();
    let path = Path::parse("p:$.result.ok[4294967296]").unwrap();
    assert!(select(&observation, &path.segments).unwrap().is_none());
}
