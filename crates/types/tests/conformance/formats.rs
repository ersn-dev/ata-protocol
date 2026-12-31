//! Reader and schema agreement for the scenario and contract formats, including the
//! negative cases.

use ata_types::api::ErrorCode;
use ata_types::contract::{Contract, Path, Segment};
use ata_types::decisions::Decisions;
use ata_types::json::{
    canonical_json, digest, parse_strict, serde_json::Value as Json, serde_json::json,
};
use ata_types::scenario::{PointObservation, Scenario};
use ata_types::sides::SideIdentity;
use ata_types::state::{
    Head, History, LogEvent, MANIFEST_SNAPSHOT_SCHEMA, Session, SigningKey, SnapshotFileEntry,
    ToolSnapshot, verification_context,
};

fn validator(name: &str, text: &str) -> jsonschema::Validator {
    let schema = |text: &str| parse_strict(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "urn:ata-protocol:schema:value:0",
            schema(include_str!("../../../../schemas/value.schema.json")),
        )
        .unwrap()
        .add(
            "urn:ata-protocol:schema:scenario:0",
            schema(include_str!("../../../../schemas/scenario.schema.json")),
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
        include_str!("../../../../schemas/scenario.schema.json"),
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
        include_str!("../../../../schemas/scenario.schema.json"),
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
        include_str!("../../../../schemas/contract.schema.json"),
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
fn manifest_snapshot_reader_and_schema_agree() {
    let schema = validator(
        "manifest-snapshot",
        include_str!("../../../../schemas/manifest-snapshot.schema.json"),
    );
    let d1 = format!("sha256:{}", "a".repeat(64));
    let d2 = format!("sha256:{}", "b".repeat(64));
    let d3 = format!("sha256:{}", "c".repeat(64));
    let snapshot = ToolSnapshot {
        schema: MANIFEST_SNAPSHOT_SCHEMA.into(),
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
        "schema": MANIFEST_SNAPSHOT_SCHEMA,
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
        json!({"schema": "urn:ata-protocol:schema:manifest-snapshot:1", "manifest": d1, "files": []}),
        json!({"schema": "urn:ata-protocol:schema:tool-snapshot:0", "manifest": d1, "files": []}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": "sha256:short", "files": []}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [], "extra": true}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": ".", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "./a.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a/./b.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a/.", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "/a.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a/", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a//b.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a\\b.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "C:a.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a\0b.py", "digest": d2, "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a.py", "digest": "bad", "executable": false}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a.py", "digest": d2}]}),
        json!({"schema": MANIFEST_SNAPSHOT_SCHEMA, "manifest": d1, "files": [{"path": "a.py", "digest": d2, "executable": false, "extra": 1}]}),
    ] {
        let text = canonical_json(&bad).unwrap();
        assert!(
            text.parse::<ToolSnapshot>().is_err(),
            "reader accepted {bad}"
        );
        assert!(!schema.is_valid(&bad), "schema accepted {bad}");
    }

    let unsorted = json!({
        "schema": MANIFEST_SNAPSHOT_SCHEMA,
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

fn state_fixture() -> Json {
    parse_strict(include_str!("../../../../conformance/state/cases.json")).unwrap()
}

fn state_json(text: &str) -> Json {
    parse_strict(text).unwrap()
}

fn state_key() -> SigningKey {
    let hex = state_fixture()["key_hex"].as_str().unwrap().to_owned();
    let mut key = [0; 32];
    for (byte, pair) in key.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    SigningKey::new(key)
}

#[test]
fn state_files_conform_to_the_readers_and_schemas() {
    let head = state_json(include_str!("../../../../schemas/head.schema.json"));
    let mut registry = jsonschema::Registry::new()
        .add("urn:ata-protocol:schema:head:0", head.clone())
        .unwrap();
    for (id, text) in [
        (
            "value:0",
            include_str!("../../../../schemas/value.schema.json"),
        ),
        (
            "scenario:0",
            include_str!("../../../../schemas/scenario.schema.json"),
        ),
        (
            "evidence:1",
            include_str!("../../../../schemas/evidence.schema.json"),
        ),
    ] {
        registry = registry
            .add(format!("urn:ata-protocol:schema:{id}"), state_json(text))
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    let compile = |text: &str| {
        jsonschema::options()
            .with_registry(&registry)
            .build(&state_json(text))
            .unwrap()
    };
    let session = compile(include_str!("../../../../schemas/session.schema.json"));
    let log = compile(include_str!("../../../../schemas/log.schema.json"));
    let head = compile(&head.to_string());
    let decisions = compile(r##"{"$ref": "urn:ata-protocol:schema:evidence:1#/$defs/decisions"}"##);

    for case in state_fixture()["cases"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let name = case["name"].as_str().unwrap();
        let (schema, canonical) = match case["format"].as_str().unwrap() {
            "session" => (&session, input.parse::<Session>().map(|v| v.to_canonical())),
            "log" => (&log, input.parse::<LogEvent>().map(|v| v.to_canonical())),
            "head" => (&head, input.parse::<Head>().map(|v| v.to_canonical())),
            "decisions" => (
                &decisions,
                input.parse::<Decisions>().map(|v| v.to_canonical()),
            ),
            other => panic!("unknown state format {other}"),
        };
        // Unlike the reader, a schema cannot see duplicate members of its input.
        let instance: Json = serde_json::from_str(input).unwrap();
        match case["rejected_by"].as_str() {
            Some(by) => {
                assert_eq!(schema.is_valid(&instance), by == "reader", "{name}: schema");
                assert_eq!(
                    canonical.unwrap_err().code,
                    ErrorCode::InvalidStateFile,
                    "{name}"
                );
            }
            None => {
                assert_eq!(case["valid"], true, "{name}");
                schema
                    .validate(&instance)
                    .unwrap_or_else(|err| panic!("{name}: {err}"));
                assert_eq!(
                    canonical.unwrap(),
                    case["canonical"].as_str().unwrap(),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn chains_verify_against_the_local_pin_and_key() {
    let key = state_key();
    for chain in state_fixture()["chains"].as_array().unwrap() {
        let name = chain["name"].as_str().unwrap();
        let lines = chain["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().parse::<LogEvent>().unwrap())
            .collect();
        let pin =
            (!chain["pin"].is_null()).then(|| chain["pin"].to_string().parse::<Head>().unwrap());
        let key = (chain["key"] == true).then_some(&key);
        let result = History::verify(lines, key, pin);
        let expected = &chain["expected"];
        if let Some(code) = expected["error"].as_str() {
            assert_eq!(result.unwrap_err().code.as_str(), code, "{name}");
            continue;
        }
        let history = result.unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(
            history.trusted_from,
            expected["trusted_from"].as_u64(),
            "{name}"
        );
        let recovery = history
            .recovery
            .map(|reason| serde_json::to_value(reason).unwrap());
        assert_eq!(
            recovery.unwrap_or(Json::Null),
            expected["recovery"],
            "{name}"
        );
        assert_eq!(
            serde_json::to_value(history.mode).unwrap(),
            expected["mode"],
            "{name}"
        );
    }
}

#[test]
fn verification_context_digest_is_independent_of_capability_order() {
    let session: Session = r#"{"manifest_name":"fake","project_id":"0123456789abcdef0123456789abcdef","schema":"urn:ata-protocol:schema:session:1","target":"fake-dst","workspace":"migrated"}"#
        .parse()
        .unwrap();
    let original = SideIdentity {
        tool: "fake".into(),
        version: "0.1.0".into(),
        name: "fake-src".into(),
        observations: vec![],
    };
    let mut target = SideIdentity {
        name: "fake-dst".into(),
        observations: vec!["stdout".into(), "args_after".into()],
        ..original.clone()
    };
    let digest = verification_context("a/λ", &session, original.clone(), target.clone());
    assert_eq!(
        digest,
        "sha256:33c9b9ddfbe31df6a0b22c2dae2a6441f45170a4647c90467982fe46976383a6"
    );
    target.observations.reverse();
    assert_eq!(
        verification_context("a/λ", &session, original, target),
        digest
    );
}

#[test]
fn api_exchanges_conform_to_the_api_schema() {
    let schemas = [
        (
            "session",
            include_str!("../../../../schemas/session.schema.json"),
        ),
        ("head", include_str!("../../../../schemas/head.schema.json")),
        ("log", include_str!("../../../../schemas/log.schema.json")),
        (
            "value",
            include_str!("../../../../schemas/value.schema.json"),
        ),
        (
            "scenario",
            include_str!("../../../../schemas/scenario.schema.json"),
        ),
        (
            "evidence",
            include_str!("../../../../schemas/evidence.schema.json"),
        ),
    ];
    let mut registry = jsonschema::Registry::new();
    for (name, text) in schemas {
        registry = registry
            .add(
                format!("urn:ata-protocol:schema:{name}:0"),
                state_json(text),
            )
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    let api = jsonschema::options()
        .with_registry(&registry)
        .build(&state_json(include_str!(
            "../../../../schemas/api.schema.json"
        )))
        .unwrap();
    let fixture = state_json(include_str!("../../../../conformance/state/api.json"));
    for case in fixture["exchanges"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let errors: Vec<_> = api
            .iter_errors(&case["exchange"])
            .map(|err| err.to_string())
            .collect();
        assert_eq!(
            errors.is_empty(),
            case["valid"] == true,
            "{name}: {errors:?}"
        );
    }
}

#[test]
fn propose_replaces_enforces_positive_safe_integer_bounds() {
    let candidate = format!("sha256:{}", "a".repeat(64));
    let sig = format!("hmac-sha256:{}", "0".repeat(64));
    let line = |replaces: serde_json::Value| {
        canonical_json(&serde_json::json!({
            "seq": 1,
            "prev_digest": null,
            "event": "propose",
            "id": "p-1",
            "at": "2026-12-04T10:11:12Z",
            "unit": "a",
            "action": "re-record",
            "candidate_digest": candidate,
            "replaces": replaces,
            "reason": "refresh",
            "sig": sig,
        }))
        .unwrap()
    };

    assert!(line(serde_json::Value::Null).parse::<LogEvent>().is_ok());
    assert!(line(serde_json::json!(1)).parse::<LogEvent>().is_ok());
    assert_eq!(
        line(serde_json::json!(0))
            .parse::<LogEvent>()
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
    assert_eq!(
        line(serde_json::json!(9_007_199_254_740_992_u64))
            .parse::<LogEvent>()
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
}

#[test]
fn schemas_accept_independence_kind_host_binding_meets_requirement_differences_and_manifest_name() {
    let d1 = format!("sha256:{}", "a".repeat(64));
    let d2 = format!("sha256:{}", "b".repeat(64));
    let d3 = format!("sha256:{}", "c".repeat(64));

    let session_schema = validator(
        "session",
        include_str!("../../../../schemas/session.schema.json"),
    );
    let session_doc = json!({
        "schema": "urn:ata-protocol:schema:session:1",
        "project_id": "0123456789abcdef0123456789abcdef",
        "manifest_name": "http-service",
        "target": "drafts",
        "workspace": "migrated",
        "snapshot": true
    });
    assert!(
        session_schema.is_valid(&session_doc),
        "session schema rejected manifest_name"
    );
    assert!(
        canonical_json(&session_doc)
            .unwrap()
            .parse::<Session>()
            .is_ok()
    );

    let evidence_schema = validator(
        "evidence",
        include_str!("../../../../schemas/evidence.schema.json"),
    );
    let evidence_item = json!({
        "schema": "urn:ata-protocol:schema:evidence:1",
        "check": "no-orig",
        "kind": "independence",
        "claim": "no calls to original",
        "scenarios_digest": d1,
        "checker": {"name": "no-orig", "version": "1.0.0", "digest": d2},
        "bound": {"host": d3, "target-artifact": d2},
        "status": "pass"
    });
    let item_errors: Vec<_> = evidence_schema
        .iter_errors(&evidence_item)
        .map(|err| err.to_string())
        .collect();
    assert!(
        item_errors.is_empty(),
        "evidence item errors: {item_errors:?}"
    );

    let report = json!({
        "schema": "urn:ata-protocol:schema:evidence:1",
        "decisions": {
            "mode": "ask",
            "mode_changes": [],
            "accepted": [],
            "undecided": []
        },
        "inputs_digest": d1,
        "passed": true,
        "bound": {"host": d3, "baseline-set": d2, "contract": d1},
        "contract": {"state": "approved", "digest": d1},
        "arm_plan_digest": d1,
        "target_observations_digest": d2,
        "original_observations_digest": d3,
        "kernel_checks": {
            "bindings": "pass",
            "baseline_reproduction": "pass",
            "completeness": "pass",
            "comparison": "pass"
        },
        "independence": {
            "sealed": {"status": "not-run", "batch_size": 0},
            "execution_isolation": {"method": "temp-dir", "original_absent_checked": true}
        },
        "items": [evidence_item],
        "arms": [{
            "kind": "visible",
            "counts": {"meets-requirement": 1},
            "points": [{
                "scenario_id": d1,
                "point": "end",
                "outcomes": [{
                    "category": "new-requirement",
                    "status": "meets-requirement",
                    "rule_id": "r1",
                    "path": "end:$.result.ok",
                    "expectation": {"result": {"ok": 2}},
                    "differences": [{
                        "path": "end:$.result.ok",
                        "kind": "value",
                        "expected": "1",
                        "actual": "2"
                    }],
                    "accepted_by": "user"
                }]
            }],
            "unapplied": []
        }]
    });
    let report_errors: Vec<_> = evidence_schema
        .iter_errors(&report)
        .map(|err| err.to_string())
        .collect();
    assert!(
        report_errors.is_empty(),
        "evidence report errors: {report_errors:?}"
    );

    let policy_schema = validator(
        "policy",
        include_str!("../../../../schemas/policy.schema.json"),
    );
    let policy_doc = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "calc",
        "revision": 1,
        "checks": {
            "no-orig": {
                "kind": "independence",
                "checker": {"name": "no-orig", "digest": d2},
                "scenarios": "selection",
                "bound": ["host", "target-artifact"]
            }
        }
    });
    let policy_errors: Vec<_> = policy_schema
        .iter_errors(&policy_doc)
        .map(|err| err.to_string())
        .collect();
    assert!(
        policy_errors.is_empty(),
        "policy schema errors: {policy_errors:?}"
    );
    assert!(ata_types::policy::GatePolicy::from_json(&policy_doc).is_ok());

    let checker_request_schema = validator(
        "checker-request",
        include_str!("../../../../schemas/checker-request.schema.json"),
    );
    let checker_req = json!({
        "schema": "urn:ata-protocol:schema:checker-request:0",
        "check": "no-orig",
        "kind": "independence",
        "checker": {"name": "no-orig", "version": "1.0.0", "digest": d2},
        "scenario_ids": [d1],
        "bound": {"host": d3, "target-artifact": d2},
        "slots": {},
        "bindings": {"files": {}, "lock_files": {}, "artifacts": {}}
    });
    let req_errors: Vec<_> = checker_request_schema
        .iter_errors(&checker_req)
        .map(|err| err.to_string())
        .collect();
    assert!(
        req_errors.is_empty(),
        "checker-request schema errors: {req_errors:?}"
    );
}
