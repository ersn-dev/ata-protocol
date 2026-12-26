//! Built-in language-neutral canonical value fuzzer for sealed scenario generation (issue #74).

use std::collections::BTreeSet;

use ata_types::api::ApiError;
use ata_types::json::serde_json::Value as Json;
use ata_types::scenario::{ProducerIdentity, ProvenanceRecord, Scenario};
use ata_types::value::{Data, Int, Value};

use crate::store::entropy;

/// Built-in fuzzer producer name stamped in scenario provenance.
pub const DEFAULT_FUZZER_NAME: &str = "default";

/// Built-in fuzzer producer version stamped in scenario provenance.
pub const DEFAULT_FUZZER_VERSION: &str = "0.1.0";

/// Largest nonnegative safe integer (2^53 - 1) allowed for provenance seeds.
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// Deterministic SplitMix64 PRNG (zero external dependencies).
pub struct Rng(u64);

impl Rng {
    /// The same `seed` always gives the same numbers.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `bound`; 0 when `bound` is 0.
    pub fn usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

/// Generate as [`generate`] does, from a fresh secret seed. No scenario carries one, so those
/// that a gate reveals say nothing about the others.
pub fn generate_secret(
    seeds: &[Scenario],
    count: usize,
    producer: ProducerIdentity,
    exclude_ids: &BTreeSet<String>,
) -> Result<Vec<Scenario>, ApiError> {
    let mut seed = [0; 8];
    entropy(&mut seed)?;
    let mut generated = generate(
        seeds,
        count,
        u64::from_le_bytes(seed),
        producer,
        exclude_ids,
    );
    for record in generated
        .iter_mut()
        .flat_map(|scenario| scenario.provenance.iter_mut().flatten())
    {
        record.seed = None;
    }
    Ok(generated)
}

/// Generate up to `count` unique valid scenarios by mutating `seeds` deterministically from `seed`.
///
/// Every returned scenario has a distinct `scenario_id` not present in `exclude_ids` or `seeds`,
/// and carries a `ProvenanceRecord` stamped with `producer` and the per-scenario seed.
pub fn generate(
    seeds: &[Scenario],
    count: usize,
    seed: u64,
    producer: ProducerIdentity,
    exclude_ids: &BTreeSet<String>,
) -> Vec<Scenario> {
    if seeds.is_empty() || count == 0 {
        return Vec::new();
    }
    let mut seen: BTreeSet<String> = exclude_ids.clone();
    for s in seeds {
        seen.insert(s.scenario_id.clone());
    }
    let mut master = Rng::new(seed);
    let mut out = Vec::with_capacity(count);
    let max_attempts = count.saturating_mul(20).max(64);
    for _ in 0..max_attempts {
        if out.len() >= count {
            break;
        }
        let scenario_seed = master.next_u64() & MAX_SAFE_INT;
        let base = &seeds[master.usize(seeds.len())];
        let mut step_rng = Rng::new(scenario_seed);
        let mutated_body = mutate_body(&base.body, &mut step_rng);
        let Ok(mut scenario) = Scenario::from_body(mutated_body) else {
            continue;
        };
        if seen.insert(scenario.scenario_id.clone()) {
            scenario.provenance = Some(vec![ProvenanceRecord {
                producer: producer.clone(),
                seed: Some(scenario_seed),
            }]);
            out.push(scenario);
        }
    }
    out
}

fn mutate_body(body: &Json, rng: &mut Rng) -> Json {
    let mut body = body.clone();
    let Some(steps) = body.get_mut("steps").and_then(Json::as_array_mut) else {
        return body;
    };
    for step in steps {
        let Some(members) = step.as_object_mut() else {
            continue;
        };
        let action = members
            .get("action")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned();
        let Some(raw_input) = members.get("input") else {
            continue;
        };
        let Ok(input) = Value::from_json(raw_input) else {
            continue;
        };
        let mutated = match action.as_str() {
            "call" => mutate_call_input(input, rng),
            "run" => mutate_run_input(input, rng),
            _ => mutate_value(input, rng, 0),
        };
        members.insert("input".to_owned(), mutated.to_json());
    }
    body
}

/// `function-call` profile (`action == "call"`): preserve `fn`, outer map keys (`fn`, `args`,
/// `kwargs`), `kwargs` keys, and `args` arity (mutate each argument value in place).
fn mutate_call_input(mut value: Value, rng: &mut Rng) -> Value {
    let Data::Map(entries) = &mut value.data else {
        return mutate_value(value, rng, 0);
    };
    for (k, v) in entries.iter_mut() {
        let key_str = match &k.data {
            Data::String(s) => Some(s.as_str()),
            _ => None,
        };
        match key_str {
            Some("fn") => {}
            Some("args") => {
                if let Data::List(items) = &mut v.data {
                    for item in items.iter_mut() {
                        let taken = std::mem::replace(
                            item,
                            Value {
                                data: Data::Null,
                                native: None,
                            },
                        );
                        *item = mutate_value(taken, rng, 0);
                    }
                }
            }
            Some("kwargs") => {
                if let Data::Map(kw_entries) = &mut v.data {
                    for (_, kw_val) in kw_entries.iter_mut() {
                        let taken = std::mem::replace(
                            kw_val,
                            Value {
                                data: Data::Null,
                                native: None,
                            },
                        );
                        *kw_val = mutate_value(taken, rng, 0);
                    }
                }
            }
            _ => {
                let taken = std::mem::replace(
                    v,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                *v = mutate_value(taken, rng, 0);
            }
        }
    }
    value
}

/// `command` profile (`action == "run"`): preserve outer map keys (`args`, `stdin`, `env`) and
/// `env` variable names; mutate `stdin` (`$bytes`), `env` string values, and non-flag `args`
/// elements (skipping elements starting with `'-'`).
fn mutate_run_input(mut value: Value, rng: &mut Rng) -> Value {
    let Data::Map(entries) = &mut value.data else {
        return mutate_value(value, rng, 0);
    };
    for (k, v) in entries.iter_mut() {
        let key_str = match &k.data {
            Data::String(s) => Some(s.as_str()),
            _ => None,
        };
        match key_str {
            Some("args") => {
                if let Data::List(items) = &mut v.data {
                    for item in items.iter_mut() {
                        if let Data::String(s) = &mut item.data
                            && !s.starts_with('-')
                        {
                            *s = mutate_string(s, rng);
                        }
                    }
                }
            }
            Some("stdin") => match &mut v.data {
                Data::Bytes(bytes) => {
                    if let Ok(text) = std::str::from_utf8(bytes) {
                        *bytes = mutate_string(text, rng).into_bytes();
                    } else {
                        *bytes = mutate_bytes(bytes, rng);
                    }
                }
                Data::String(s) => *s = mutate_string(s, rng),
                _ => {}
            },
            Some("env") => {
                if let Data::Map(env_entries) = &mut v.data {
                    for (_, env_val) in env_entries.iter_mut() {
                        if let Data::String(s) = &mut env_val.data {
                            *s = mutate_string(s, rng);
                        }
                    }
                }
            }
            _ => {
                let taken = std::mem::replace(
                    v,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                *v = mutate_value(taken, rng, 0);
            }
        }
    }
    value
}

fn mutate_value(mut value: Value, rng: &mut Rng, depth: usize) -> Value {
    if depth > 16 {
        return value;
    }
    match &mut value.data {
        Data::Null => {}
        Data::Bool(b) => {
            *b = if rng.bool() { !*b } else { rng.bool() };
        }
        Data::Int(int) => {
            *int = mutate_int(int, rng);
        }
        Data::Float(f) => {
            *f = mutate_float(*f, rng);
        }
        Data::String(s) => {
            *s = mutate_string(s, rng);
        }
        Data::Bytes(b) => {
            *b = mutate_bytes(b, rng);
        }
        Data::List(items) => {
            mutate_list(items, rng, depth + 1);
        }
        Data::Map(entries) => {
            for (_, v) in entries.iter_mut() {
                let taken = std::mem::replace(
                    v,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                *v = mutate_value(taken, rng, depth + 1);
            }
        }
        Data::Extension { .. } => {}
    }
    value
}

fn mutate_int(int: &Int, rng: &mut Rng) -> Int {
    const BOUNDARIES: &[i64] = &[
        0,
        1,
        -1,
        2,
        -2,
        7,
        -7,
        42,
        -42,
        100,
        -100,
        1024,
        -1024,
        i32::MAX as i64,
        i32::MIN as i64,
    ];
    let current = int.as_str().parse::<i64>().unwrap_or(0);
    let next = match rng.usize(5) {
        0 => BOUNDARIES[rng.usize(BOUNDARIES.len())],
        1 => {
            let delta = (rng.next_u64() % 21) as i64 - 10;
            let delta = if delta == 0 { 1 } else { delta };
            current.saturating_add(delta)
        }
        2 => current.saturating_neg(),
        3 => current
            .saturating_mul(2)
            .saturating_add(if rng.bool() { 1 } else { -1 }),
        _ => (rng.next_u64() % 2001) as i64 - 1000,
    };
    Int::from_i64(next)
}

fn mutate_float(f: f64, rng: &mut Rng) -> f64 {
    const INTERESTING: &[f64] = &[
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        -0.5,
        2.5,
        -2.5,
        1e-6,
        1e6,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    match rng.usize(4) {
        0 => INTERESTING[rng.usize(INTERESTING.len())],
        1 if f.is_finite() => {
            let delta = ((rng.next_u64() % 200) as f64 - 100.0) / 10.0;
            f + delta
        }
        2 if f.is_finite() => -f,
        _ => ((rng.next_u64() % 10_000) as f64 - 5_000.0) / 100.0,
    }
}

fn mutate_string(s: &str, rng: &mut Rng) -> String {
    const INTERESTING: &[&str] = &[
        "",
        " ",
        "a",
        "0",
        "-1",
        "true",
        "null",
        "hello",
        "caf\u{00e9}",
        "line1\nline2",
        "a/b/c",
        "   padded   ",
    ];
    match rng.usize(5) {
        0 => INTERESTING[rng.usize(INTERESTING.len())].to_owned(),
        1 => {
            let ch = (b'a' + (rng.next_u64() % 26) as u8) as char;
            let mut out = s.to_owned();
            out.push(ch);
            out
        }
        2 => {
            let mut chars: Vec<char> = s.chars().collect();
            if chars.is_empty() {
                "x".to_owned()
            } else {
                let idx = rng.usize(chars.len());
                chars[idx] = (b'a' + (rng.next_u64() % 26) as u8) as char;
                chars.into_iter().collect()
            }
        }
        3 => s.chars().rev().collect(),
        _ => {
            let len = 1 + rng.usize(12);
            (0..len)
                .map(|_| (b'a' + (rng.next_u64() % 26) as u8) as char)
                .collect()
        }
    }
}

fn mutate_bytes(bytes: &[u8], rng: &mut Rng) -> Vec<u8> {
    match rng.usize(4) {
        0 => Vec::new(),
        1 => {
            let mut out = bytes.to_vec();
            out.push((rng.next_u64() & 0xff) as u8);
            out
        }
        2 if !bytes.is_empty() => {
            let mut out = bytes.to_vec();
            let idx = rng.usize(out.len());
            out[idx] ^= 1u8 << (rng.next_u64() % 8);
            out
        }
        _ => {
            let len = 1 + rng.usize(8);
            (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect()
        }
    }
}

fn mutate_list(items: &mut Vec<Value>, rng: &mut Rng, depth: usize) {
    if items.is_empty() {
        return;
    }
    match rng.usize(4) {
        0 => {
            let idx = rng.usize(items.len());
            let taken = std::mem::replace(
                &mut items[idx],
                Value {
                    data: Data::Null,
                    native: None,
                },
            );
            items[idx] = mutate_value(taken, rng, depth);
        }
        1 if items.len() >= 2 => {
            let i = rng.usize(items.len());
            let j = rng.usize(items.len());
            items.swap(i, j);
        }
        2 if items.len() < 16 => {
            let idx = rng.usize(items.len());
            let cloned = mutate_value(items[idx].clone(), rng, depth);
            items.push(cloned);
        }
        _ => {
            for item in items.iter_mut() {
                let taken = std::mem::replace(
                    item,
                    Value {
                        data: Data::Null,
                        native: None,
                    },
                );
                *item = mutate_value(taken, rng, depth);
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
}
