//! Language-independent fixtures and schemas for ADR-018.

use ata_plugin_host::Manifest;
use ata_types::json::{canonical_json, parse_strict};
use serde_json::{Value as Json, json};

const MANIFEST: &str = include_str!("../../../schemas/plugin.schema.json");
const RPC: &str = include_str!("../../../schemas/plugin-rpc.schema.json");
const COMMON: &str = include_str!("../../../schemas/common.schema.json");
const REQUESTS: &str = include_str!("../../../conformance/protocol/session.requests.ndjson");
const RESPONSES: &str = include_str!("../../../conformance/protocol/session.responses.ndjson");

#[test]
fn manifest_cases() {
    let registry = registry([COMMON]);
    let schema = jsonschema::options()
        .with_registry(&registry)
        .build(&parse_strict(MANIFEST).unwrap())
        .unwrap();
    let cases = parse_strict(include_str!(
        "../../../conformance/protocol/manifest-cases.json"
    ))
    .unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let name = &case["name"];
        let input = case["input"].as_str().unwrap();
        let parsed: Manifest = match input.parse() {
            Ok(manifest) => manifest,
            Err(err) => {
                assert_eq!(case["valid"], false, "{name}: {err:?}");
                let json: Json = serde_json::from_str(input).unwrap();
                assert_eq!(
                    schema.is_valid(&json),
                    case["rejected_by"] == "reader",
                    "{name}"
                );
                continue;
            }
        };
        assert_eq!(case["valid"], true, "{name}: {parsed:?}");
        let json = parse_strict(input).unwrap();
        assert!(schema.is_valid(&json), "{name}");
        assert_eq!(
            canonical_json(&json).unwrap(),
            case["canonical"].as_str().unwrap()
        );
    }
}

fn registry<const N: usize>(texts: [&str; N]) -> jsonschema::Registry<'static> {
    texts
        .into_iter()
        .fold(jsonschema::Registry::new(), |registry, text| {
            let schema = parse_strict(text).unwrap();
            let id = schema["$id"].as_str().unwrap().to_owned();
            registry.add(id, schema).unwrap()
        })
        .prepare()
        .unwrap()
}

#[test]
fn transcript_messages_match_envelopes_and_method_shapes() {
    let rpc = parse_strict(RPC).unwrap();
    let registry = registry([
        COMMON,
        RPC,
        MANIFEST,
        include_str!("../../../schemas/idl.schema.json"),
        include_str!("../../../schemas/trace.schema.json"),
        include_str!("../../../schemas/value.schema.json"),
    ]);
    let options = jsonschema::options().with_registry(&registry);
    let schema = options.build(&rpc).unwrap();
    assert!(REQUESTS.ends_with('\n') && RESPONSES.ends_with('\n'));
    assert_eq!(REQUESTS.lines().count(), RESPONSES.lines().count());
    for (request, response) in REQUESTS.lines().zip(RESPONSES.lines()) {
        let request = parse_strict(request).unwrap();
        let reply = parse_strict(response).unwrap();
        schema
            .validate(&request)
            .unwrap_or_else(|err| panic!("{request}: {err}"));
        schema
            .validate(&reply)
            .unwrap_or_else(|err| panic!("{reply}: {err}"));
        assert_eq!(request["id"], reply["id"]);
        let result = if reply.get("error").is_some() {
            "error"
        } else {
            match request["method"].as_str().unwrap() {
                "initialize" => "initializeResponse",
                "source.discover" => "sourceDiscoverResponse",
                "source.revision" | "target.revision" | "target.prepare" => "revisionResponse",
                "source.record" => "sourceRecordResponse",
                "target.scaffold" => "targetScaffoldResponse",
                "target.run" => "targetRunResponse",
                "target.check" => "targetCheckResponse",
                "shutdown" => "shutdownResponse",
                method => panic!("unexpected transcript method {method}"),
            }
        };
        let method_schema = options
            .build(&json!({"$ref":format!("urn:ata-protocol:schema:plugin-rpc:0#/$defs/{result}")}))
            .unwrap();
        method_schema
            .validate(&reply)
            .unwrap_or_else(|err| panic!("{reply}: {err}"));
    }
}
