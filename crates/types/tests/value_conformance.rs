//! Runs `conformance/value/cases.json` (ADR-015) against the reader, the canonical writer and
//! `schemas/value.schema.json`.

use std::fs;
use std::path::PathBuf;
use std::thread;

use ata_types::json::parse_strict;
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
    // The "1024 levels of nesting" case exercises recursive `serde_json`
    // deserialization and `jsonschema` validation, which exceed the default
    // 2 MiB test-thread stack in unoptimized debug builds (especially on
    // arm64, macOS, and Windows). `ata_types::value::Value` itself is
    // iterative and does not need the extra stack.
    let handle = thread::Builder::new()
        .name("value_cases".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(run_value_cases)
        .expect("spawn value_cases thread");
    if let Err(payload) = handle.join() {
        std::panic::resume_unwind(payload);
    }
}

fn run_value_cases() {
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
            if case["rejected_by"] == "reader" && !json(input).is_some_and(|j| schema.is_valid(&j))
            {
                fail("reader-only case is not valid against the schema".into());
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

#[test]
fn strict_json_preserves_number_tokens_and_treats_marker_objects_as_objects() {
    let json = parse_strict(r#"[-0, 3.0, 3E+0, {"$serde_json::private::Number":"5"}]"#).unwrap();
    assert_eq!(json[0].as_number().unwrap().as_str(), "-0");
    assert_eq!(json[1].as_number().unwrap().as_str(), "3.0");
    assert_eq!(json[2].as_number().unwrap().as_str(), "3e+0");
    assert_eq!(json[3]["$serde_json::private::Number"], "5");
    assert!("\"\\ud800\"".parse::<Value>().is_err());
    assert!("[1,".parse::<Value>().is_err());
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
    let mut item = &json;
    for _ in 0..depth {
        item = &item.as_array().unwrap()[0];
    }
    assert_eq!(item, &Json::from(0));
    let err = text.parse::<Value>().unwrap_err();
    assert!(err.reason.contains("levels deep"), "{err}");
}
