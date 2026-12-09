//! Runs `conformance/state/cases.json` (ADR-019, ADR-021) against the readers, the signer, the
//! chain verifier and the state schemas.

use super::*;
use crate::protocol::RoleIdentity;
use serde_json::Value as Json;

fn fixture() -> Json {
    parse_strict(include_str!("../../../../conformance/state/cases.json")).unwrap()
}

fn json(text: &str) -> Json {
    parse_strict(text).unwrap()
}

fn key() -> SigningKey {
    let hex = fixture()["key_hex"].as_str().unwrap().to_owned();
    let mut key = [0; 32];
    for (byte, pair) in key.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    SigningKey::new(key)
}

#[test]
fn state_files_conform_to_the_readers_and_schemas() {
    let head = json(include_str!("../../../../schemas/head.schema.json"));
    let registry = jsonschema::Registry::new()
        .add("urn:ata-protocol:schema:head:0", head.clone())
        .unwrap()
        .prepare()
        .unwrap();
    let compile = |text: &str| {
        jsonschema::options()
            .with_registry(&registry)
            .build(&json(text))
            .unwrap()
    };
    let session = compile(include_str!("../../../../schemas/session.schema.json"));
    let log = compile(include_str!("../../../../schemas/log.schema.json"));
    let head = compile(&head.to_string());

    for case in fixture()["cases"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let name = case["name"].as_str().unwrap();
        let (schema, canonical) = match case["format"].as_str().unwrap() {
            "session" => (&session, input.parse::<Session>().map(|v| v.to_canonical())),
            "log" => (&log, input.parse::<LogEvent>().map(|v| v.to_canonical())),
            "head" => (&head, input.parse::<Head>().map(|v| v.to_canonical())),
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
fn signatures_bind_the_whole_canonical_line() {
    let key = key();
    let other = SigningKey::new([255; 32]);
    for vector in fixture()["hmac"].as_array().unwrap() {
        let name = vector["name"].as_str().unwrap();
        let input = vector["signing_input"].as_str().unwrap();
        assert_eq!(
            key.sign(input),
            vector["signature"].as_str().unwrap(),
            "{name}"
        );
        let line: LogEvent = vector["line"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            line.to_canonical(),
            vector["line"].as_str().unwrap(),
            "{name}"
        );
        assert_eq!(
            line.head().to_canonical(),
            vector["head"].as_str().unwrap(),
            "{name}"
        );
        assert!(line.authenticates(&key), "{name}");
        assert!(!line.authenticates(&other), "{name}");
        let previous = Head {
            seq: line.seq - 1,
            digest: line.prev.clone().unwrap(),
        };
        assert_eq!(
            LogEvent::new(line.event.clone(), Some(previous), &key).unwrap(),
            line
        );
        let mut changed = line.clone();
        changed.seq += 1;
        assert!(!changed.authenticates(&key), "{name}: sequence is signed");
    }
}

#[test]
fn chains_verify_against_the_local_pin_and_key() {
    let key = key();
    for chain in fixture()["chains"].as_array().unwrap() {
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
    }
}

#[test]
fn verification_context_digest_is_independent_of_capability_order() {
    let session: Session = r#"{"out":"port","repo_id":"0123456789abcdef0123456789abcdef","schema":"urn:ata-protocol:schema:session:0","source":{"plugin":"fake","role":"fake-src"},"target":{"plugin":"fake","role":"fake-dst"}}"#
        .parse()
        .unwrap();
    let source = RoleIdentity {
        plugin: "fake".into(),
        version: "0.1.0".into(),
        role: "fake-src".into(),
        checks: vec![],
        observes: vec![],
    };
    let mut target = RoleIdentity {
        role: "fake-dst".into(),
        checks: vec!["lint".into(), "format".into()],
        observes: vec!["stdout".into(), "args_after".into()],
        ..source.clone()
    };
    let digest = verification_context("a/λ", &session, source.clone(), target.clone());
    assert_eq!(
        digest,
        "sha256:f7473af44e969ea24a9a404d774e3b1e978094b3ae0a65c05e3983cccd3e2edc"
    );
    target.checks.reverse();
    target.observes.reverse();
    assert_eq!(
        verification_context("a/λ", &session, source, target),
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
            .add(format!("urn:ata-protocol:schema:{name}:0"), json(text))
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    let api = jsonschema::options()
        .with_registry(&registry)
        .build(&json(include_str!("../../../../schemas/api.schema.json")))
        .unwrap();
    let fixture = json(include_str!("../../../../conformance/state/api.json"));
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
            "prev": null,
            "event": "propose",
            "id": "d-1",
            "at": "2026-12-04T10:11:12Z",
            "unit": "a",
            "action": "re-record",
            "candidate": candidate,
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
        line(serde_json::json!(MAX_SAFE_INT + 1))
            .parse::<LogEvent>()
            .unwrap_err()
            .code,
        ErrorCode::InvalidStateFile
    );
}
