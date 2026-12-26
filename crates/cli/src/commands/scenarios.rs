//! Scenario bodies, one per line: `ata scenarios encode` turns them into a canonical scenario pool
//! (data model §2), and `ata add-inputs` reads them.

use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::Path,
};

use ata_types::{
    api::ApiError,
    json::{canonical_json, parse_strict},
    scenario::Scenario,
};
use clap::Subcommand;

use crate::{invalid_request, io_failure};

#[derive(Subcommand)]
pub(crate) enum Scenarios {
    /// Read one scenario body per line on stdin and write the canonical pool, with each
    /// computed `scenario_id`, to stdout.
    #[command(after_long_help = crate::args::ENCODE_HELP)]
    Encode,
}

pub(crate) fn run(command: Scenarios) -> Result<bool, ApiError> {
    match command {
        Scenarios::Encode => {
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .map_err(|err| invalid_request(&format!("stdin: {err}")))?;
            let pool = encode(&input).map_err(|err| invalid_request(&err))?;
            io::stdout()
                .write_all(pool.as_bytes())
                .map_err(io_failure)?;
        }
    }
    Ok(true)
}

/// Read the scenario bodies of a file, or of stdin for `-`.
pub(crate) fn read(path: &Path) -> Result<Vec<Scenario>, ApiError> {
    let failure = |err: String| invalid_request(&format!("inputs {}: {err}", path.display()));
    let text = if path.as_os_str() == "-" {
        io::read_to_string(io::stdin())
    } else {
        fs::read_to_string(path)
    }
    .map_err(|err| failure(err.to_string()))?;
    parse(&text).map_err(failure)
}

/// Encode JSON lines of scenario bodies as pool records `{"body", "scenario_id"}` in canonical
/// form, keeping their order.
fn encode(input: &str) -> Result<String, String> {
    let mut pool = String::new();
    for scenario in parse(input)? {
        pool.push_str(&canonical_json(&scenario.to_json())?);
        pool.push('\n');
    }
    Ok(pool)
}

/// Parse JSON lines of scenario bodies (ADR-015 values in short or tagged form). A repeated
/// scenario, after canonicalization, is refused rather than dropped.
fn parse(input: &str) -> Result<Vec<Scenario>, String> {
    let mut scenarios = Vec::new();
    let mut seen = HashMap::new();
    let mut lines = input.split('\n').zip(1..).peekable();
    while let Some((line, number)) = lines.next() {
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let body = parse_strict(line).map_err(|err| format!("line {number}: {err}"))?;
        let scenario = Scenario::from_body(body).map_err(|err| format!("line {number}: {err}"))?;
        if let Some(first) = seen.insert(scenario.scenario_id.clone(), number) {
            return Err(format!(
                "line {number}: repeats scenario {} from line {first}",
                scenario.scenario_id
            ));
        }
        scenarios.push(scenario);
    }
    if scenarios.is_empty() {
        return Err("expected at least one scenario body".into());
    }
    Ok(scenarios)
}

#[cfg(test)]
mod tests {
    use ata_types::json::{digest, serde_json::json};

    use super::*;

    const POINTS: &str = r#""points":{"after-call":{"after_step":0,"components":["result"]}}"#;

    fn body(input: &str) -> String {
        format!(r#"{{"steps":[{{"action":"call","input":{input}}}],{POINTS}}}"#)
    }

    #[test]
    fn encodes_bodies_as_canonical_records_with_computed_ids() {
        let input = format!(
            "{}\n{}\n",
            body(r#"{"$map":[["fn","inc"],["args",[{"$int":"1"}]]]}"#),
            body(r#"{"$list":["a",{"$bool":true}]}"#)
        );
        let pool = encode(&input).unwrap();
        let records: Vec<_> = pool
            .lines()
            .map(|line| parse_strict(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0]["body"]["steps"][0]["input"],
            json!({"$map": [["fn", "inc"], ["args", [1]]]})
        );
        assert_eq!(records[1]["body"]["steps"][0]["input"], json!(["a", true]));
        for (line, record) in pool.lines().zip(&records) {
            let canonical = canonical_json(&record["body"]).unwrap();
            assert_eq!(record["scenario_id"], digest(canonical));
            assert_eq!(line, canonical_json(record).unwrap());
            Scenario::from_json(record).unwrap();
        }
        assert!(pool.ends_with('\n') && !pool.ends_with("\n\n"));
        // A missing final newline encodes the same pool.
        assert_eq!(encode(input.trim_end()).unwrap(), pool);
    }

    #[test]
    fn refuses_repeated_scenarios_and_invalid_values() {
        let err = encode(&format!("{}\n{}\n", body("1"), body(r#"{"$int":"1"}"#))).unwrap_err();
        assert!(err.starts_with("line 2: repeats scenario sha256:"), "{err}");
        assert!(err.ends_with("from line 1"), "{err}");
        for (input, expected) in [
            (body(r#"{"a":1}"#), "line 1: "),
            (body("1.5"), "line 1: "),
            (body(r#"{"$bytes":"a"}"#), "line 1: "),
            (format!("{}\n\n", body("1")), "line 2: "),
            (r#"{"steps":[],"points":{}}"#.to_owned(), "line 1: "),
            (
                format!(r#"{{"scenario_id":"x",{}"#, &body("1")[1..]),
                "line 1: ",
            ),
            ("{\"a\":1,\"a\":2}".to_owned(), "line 1: "),
            (String::new(), "expected at least one scenario body"),
        ] {
            let err = encode(&input).unwrap_err();
            assert!(err.starts_with(expected), "{input:?}: {err}");
        }
    }
}
