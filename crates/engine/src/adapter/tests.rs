use ata_types::{
    json::canonical_json,
    trace::{CompareSettings, Header, Outcome, Trace},
};

use super::*;

#[test]
fn trace_round_trip_preserves_call_and_post_state_on_error() {
    let input =
        json!({"$map":[["fn","append"],["args",[[0]]],["kwargs",{"$map":[["named",[1]]]}]]});
    let body = json!({"steps":[{"action":"call","input":input}], "points":points()});
    let id = wire::json_digest(&body).unwrap();
    let row = canonical_json(&json!({"body":body,"scenario_id":id})).unwrap();
    let scenario = pool(row.as_bytes()).unwrap().pop().unwrap();
    let observed = observation(&scenario.input, json!({
        "result":{"error":{"kind":"x-python-56616c75654572726f72","message":"after mutation","native":"ValueError"}},
        "args_after":[[0,2]],
        "x-kwargs-after":{"$map":[["named",[1,3]]]},
        "stdout":{"$bytes":"YXBwZW5kZWQK"}
    })).unwrap();
    let trace = Trace {
        header: Header {
            unit: "effects".into(),
            lang: "python".into(),
            revision: "source-revision".into(),
            compare: CompareSettings {
                key_order: true,
                messages: false,
            },
            observes: observes(),
            extensions: BTreeMap::new(),
        },
        cases: vec![scenario.case(observed)],
    };
    let after: Trace = trace.to_canonical().parse().unwrap();
    let case = after.cases.into_iter().next().unwrap();
    assert_eq!(case.extensions["x-scenario-id"], json!(id).to_string());
    let Outcome::Error(error) = case.observation.result else {
        panic!("expected a program error")
    };
    assert_eq!(error.kind, "x-python-56616c75654572726f72");
    assert_eq!(error.message.as_deref(), Some("after mutation"));
    assert_eq!(error.native.as_deref(), Some("ValueError"));
    assert_eq!(
        case.observation.after_args.unwrap()[0].to_json(),
        json!({"$map":[
            ["fn","append"], ["args",[[0,2]]], ["kwargs",{"$map":[["named",[1,3]]]}]
        ]})
    );
    assert!(
        matches!(&case.observation.channels["stdout"].data, Data::Bytes(bytes) if bytes == b"appended\n")
    );
    let replay = Scenario::replay(case.args).unwrap();
    assert_eq!(replay.id, id);
    assert_eq!(replay.body, body);
}

#[test]
fn adapter_refuses_a_scenario_id_for_a_different_body() {
    let body = json!({"steps":[{"action":"call","input":{"$map":[["fn","append"],["args",[]]]}}], "points":points()});
    let row = canonical_json(&json!({"body":body,"scenario_id":"sha256:unrelated"})).unwrap();
    let Err(err) = pool(row.as_bytes()) else {
        panic!("expected a mismatched scenario id")
    };
    assert!(err.contains("scenario_id sha256:unrelated does not match body digest sha256:"));
}
