use super::*;
use ata_types::json::serde_json::json;

fn test_producer() -> ProducerIdentity {
    ProducerIdentity {
        name: DEFAULT_FUZZER_NAME.into(),
        version: DEFAULT_FUZZER_VERSION.into(),
        digest: format!("sha256:{}", "a".repeat(64)),
    }
}

#[test]
fn function_call_profile_preserves_fn_keys_and_arity() {
    let seed = Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {
                "$map": [
                    ["fn", "add"],
                    ["args", [1, "hello"]],
                    ["kwargs", {"$map": [["strict", true]]}]
                ]
            }
        }],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();

    let generated = generate(
        std::slice::from_ref(&seed),
        10,
        12345,
        test_producer(),
        &BTreeSet::new(),
    );
    assert_eq!(generated.len(), 10);
    for s in &generated {
        assert_ne!(s.scenario_id, seed.scenario_id);
        let prov = s.provenance.as_ref().expect("provenance stamped");
        assert_eq!(prov.len(), 1);
        assert_eq!(prov[0].producer, test_producer());
        assert!(prov[0].seed.is_some());

        let input = Value::from_json(&s.body["steps"][0]["input"]).unwrap();
        let Data::Map(entries) = input.data else {
            panic!("expected map");
        };
        assert_eq!(entries.len(), 3);
        assert!(matches!(&entries[0].0.data, Data::String(k) if k == "fn"));
        assert!(matches!(&entries[0].1.data, Data::String(v) if v == "add"));
        assert!(matches!(&entries[1].0.data, Data::String(k) if k == "args"));
        let Data::List(args) = &entries[1].1.data else {
            panic!("expected args list");
        };
        assert_eq!(args.len(), 2, "arity must be preserved");
        assert!(matches!(&entries[2].0.data, Data::String(k) if k == "kwargs"));
        let Data::Map(kw) = &entries[2].1.data else {
            panic!("expected kwargs map");
        };
        assert_eq!(kw.len(), 1);
        assert!(matches!(&kw[0].0.data, Data::String(k) if k == "strict"));
    }
}

#[test]
fn command_profile_preserves_flags_and_env_keys() {
    let seed = Scenario::from_body(json!({
        "steps": [{
            "action": "run",
            "input": {
                "$map": [
                    ["args", ["--flag", "-n", "positional"]],
                    ["stdin", {"$bytes": "aGVsbG8="}],
                    ["env", {"$map": [["MODE", "fast"]]}]
                ]
            }
        }],
        "points": {"after-run": {"after_step": 0, "components": ["stdout", "exit_code"]}}
    }))
    .unwrap();

    let generated = generate(&[seed], 8, 99, test_producer(), &BTreeSet::new());
    assert_eq!(generated.len(), 8);
    for s in &generated {
        let input = Value::from_json(&s.body["steps"][0]["input"]).unwrap();
        let Data::Map(entries) = input.data else {
            panic!("expected map");
        };
        let Data::List(args) = &entries[0].1.data else {
            panic!("expected args list");
        };
        assert!(matches!(&args[0].data, Data::String(a) if a == "--flag"));
        assert!(matches!(&args[1].data, Data::String(a) if a == "-n"));
        assert!(matches!(&entries[1].1.data, Data::Bytes(_)));
        let Data::Map(env) = &entries[2].1.data else {
            panic!("expected env map");
        };
        assert!(matches!(&env[0].0.data, Data::String(k) if k == "MODE"));
        assert!(matches!(&env[0].1.data, Data::String(_)));
    }
}

#[test]
fn generic_fallback_and_determinism() {
    let seed = Scenario::from_body(json!({
        "steps": [{
            "action": "custom-op",
            "input": {
                "$map": [
                    ["count", 5],
                    ["ratio", {"$float": 1.5}],
                    ["items", [1, 2, 3]]
                ]
            }
        }],
        "points": {"done": {"after_step": 0, "components": ["result"]}}
    }))
    .unwrap();

    let a = generate(
        std::slice::from_ref(&seed),
        6,
        777,
        test_producer(),
        &BTreeSet::new(),
    );
    let b = generate(&[seed], 6, 777, test_producer(), &BTreeSet::new());
    assert_eq!(a.len(), 6);
    assert_eq!(
        a.iter().map(|s| &s.scenario_id).collect::<Vec<_>>(),
        b.iter().map(|s| &s.scenario_id).collect::<Vec<_>>()
    );
    for s in &a {
        let input = Value::from_json(&s.body["steps"][0]["input"]).unwrap();
        let Data::Map(entries) = input.data else {
            panic!("expected map");
        };
        assert!(matches!(&entries[0].0.data, Data::String(k) if k == "count"));
        assert!(matches!(&entries[1].0.data, Data::String(k) if k == "ratio"));
        assert!(matches!(&entries[2].0.data, Data::String(k) if k == "items"));
    }
}
