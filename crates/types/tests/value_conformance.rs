//! Runs `conformance/value/cases.json` (ADR-015) against the reader, the canonical writer and
//! `schemas/value.schema.json`.

use std::fs;
use std::path::PathBuf;

use ata_types::value::{Data, Value};
use serde::Deserialize as _;
use serde_json::Value as Json;

fn repo_file(path: &str) -> String {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

/// Parses JSON as the schema sees it: no recursion limit, numbers as written.
fn json(text: &str) -> Option<Json> {
    let mut de = serde_json::Deserializer::from_str(text);
    de.disable_recursion_limit();
    let json = Json::deserialize(&mut de).ok()?;
    de.end().ok().map(|()| json)
}

fn type_name(data: &Data) -> &str {
    match data {
        Data::Null => "null",
        Data::Bool(_) => "bool",
        Data::Int(_) => "int",
        Data::Float(_) => "float",
        Data::String(_) => "string",
        Data::Bytes(_) => "bytes",
        Data::List(_) => "list",
        Data::Map(_) => "map",
        Data::Extension { .. } => "extension",
    }
}

#[test]
fn value_cases() {
    let schema = json(&repo_file("schemas/value.schema.json")).expect("schema is JSON");
    let schema = jsonschema::validator_for(&schema).expect("schema compiles");
    let cases = json(&repo_file("conformance/value/cases.json")).expect("cases are JSON");
    let cases = cases["cases"].as_array().expect("`cases` is an array");
    assert!(!cases.is_empty());

    let mut failures = Vec::new();
    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let input = case["input"].as_str().expect("case input");
        let mut fail = |what: String| failures.push(format!("{name}: {what}"));
        let read = input.parse::<Value>();

        if case["valid"] == true {
            match &read {
                Err(e) => fail(format!("reader refused a valid value: {e}")),
                Ok(value) => {
                    let canonical = value.to_canonical();
                    if canonical != case["canonical"] {
                        fail(format!(
                            "canonical {canonical}, expected {}",
                            case["canonical"]
                        ));
                    }
                    if type_name(&value.data) != case["type"] {
                        fail(format!(
                            "type {}, expected {}",
                            type_name(&value.data),
                            case["type"]
                        ));
                    }
                    match canonical.parse::<Value>() {
                        Ok(again) if again.to_canonical() == canonical => {}
                        _ => fail("canonical text does not read back to itself".into()),
                    }
                }
            }
            if !json(input).is_some_and(|j| schema.is_valid(&j)) {
                fail("schema refused a valid value".into());
            }
        } else {
            if let Ok(value) = &read {
                fail(format!(
                    "reader accepted an invalid value as {}",
                    value.to_canonical()
                ));
            }
            if case["rejected_by"] == "schema" && json(input).is_some_and(|j| schema.is_valid(&j)) {
                fail("schema accepted a value it must reject".into());
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failing case(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn deeper_than_the_limit_is_refused_without_overflow() {
    let depth = ata_types::value::MAX_DEPTH * 64;
    let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let err = text.parse::<Value>().expect_err("too deep");
    assert!(err.reason.contains("levels deep"), "{err}");
}
