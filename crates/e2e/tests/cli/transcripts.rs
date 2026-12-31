//! Replay the end-to-end transcripts with the real CLI and draft tool.

use std::{
    collections::BTreeMap,
    env, fs,
    io::Write as _,
    path::{Component, Path, PathBuf},
    process::{Command, Output},
};

use ata_runtime::response;
use ata_testkit::{fake_project, install_test_tool, turn_sealed_inputs_off};
use ata_types::{
    api::{DecideRequest, ProposalRequest},
    json::{canonical_json, parse_strict, serde_json::Value},
};

const DECISION: &str = "ATA_TRANSCRIPT_DECISION";

#[test]
fn conformance_transcripts() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/e2e");
    let mut paths: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty());
    for path in paths {
        replay(&path);
    }
}

fn replay(path: &Path) {
    let fixture = read_json(path);
    let source = &fixture["source"];
    let project = fake_project(source["program"].as_str().unwrap());
    let inputs: Vec<_> = source["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|input| input.as_i64().unwrap())
        .collect();
    let components: Vec<_> = source["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|component| component.as_str().unwrap())
        .collect();
    let config = tempfile::tempdir().unwrap();
    let tool = install_test_tool(config.path().join("inc-fixture"), &inputs, &components);
    turn_sealed_inputs_off(&tool);
    let command = |exe: &Path| {
        let mut command = Command::new(exe);
        command
            .current_dir(project.path())
            .env("ATA_MANIFEST_PATH", &tool)
            .env("XDG_DATA_HOME", config.path());
        command
    };
    let mut vars = BTreeMap::new();
    let mut snapshots = BTreeMap::new();
    for (index, step) in fixture["steps"].as_array().unwrap().iter().enumerate() {
        let location = format!("{} step {}", path.display(), index + 1);
        let object = step.as_object().unwrap();
        if let Some(edit) = object.get("file") {
            edit_file(project.path(), edit, &vars, &mut snapshots);
            continue;
        }
        let exit = step["exit"].as_i64().unwrap();
        let actual = if let Some(argv) = object.get("argv") {
            let argv = argv.as_array().unwrap();
            assert!(argv.iter().any(|arg| arg == "--json"), "{location}");
            let output = command(&ata_testkit::ata_bin())
                .args(argv.iter().map(|arg| expand(arg.as_str().unwrap(), &vars)))
                .output()
                .unwrap();
            let text = check_cli_output(&output, exit, &location);
            let parsed =
                parse_strict(text).unwrap_or_else(|err| panic!("{location}: {err}\n{text}"));
            assert_eq!(
                text,
                format!("{}\n", canonical_json(&parsed).unwrap()),
                "{location}"
            );
            parsed
        } else if object.contains_key("recover") {
            let path = config.path().join("test-recover.json");
            let output = command(&env::current_exe().unwrap())
                .args(["--exact", "transcripts::transcript_runtime_decision"])
                .env(DECISION, "")
                .env("ATA_TRANSCRIPT_RECOVER", "1")
                .env("ATA_TRANSCRIPT_RESULT", &path)
                .output()
                .unwrap();
            check_exit(&output, exit, &location);
            read_json(&path)
        } else if let Some(decision) = object.get("decision") {
            let path = config.path().join("test-decision.json");
            let proposal = expand(decision["proposal"].as_str().unwrap(), &vars);
            let output = command(&env::current_exe().unwrap())
                .args(["--exact", "transcripts::transcript_runtime_decision"])
                .env(DECISION, proposal)
                .env(
                    "ATA_TRANSCRIPT_APPROVE",
                    decision["approve"].as_bool().unwrap().to_string(),
                )
                .env("ATA_TRANSCRIPT_RESULT", &path)
                .output()
                .unwrap();
            check_exit(&output, exit, &location);
            read_json(&path)
        } else {
            panic!("{location}: expected argv, decision, recover, or file");
        };
        compare(&step["json"], &actual, &vars, &location);
        if let Some(capture) = object.get("capture") {
            for (name, pointer) in capture.as_object().unwrap() {
                let value = actual
                    .pointer(pointer.as_str().unwrap())
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("{location}: no string at {pointer}"));
                assert!(
                    vars.insert(name.clone(), value.to_owned()).is_none(),
                    "{location}: duplicate capture {name}"
                );
            }
        }
    }
}

#[test]
fn transcript_runtime_decision() {
    // The parent sets tool and key paths only in the child process, never process-globally.
    let Ok(proposal) = env::var(DECISION) else {
        return;
    };
    let path = env::var_os("ATA_TRANSCRIPT_RESULT").unwrap();
    let (project, config) = (PathBuf::from("."), ata_runtime::RuntimeConfig::from_env());
    if env::var_os("ATA_TRANSCRIPT_RECOVER").is_some() {
        let recovery = ata_runtime::recovery::review(project, config).unwrap();
        let recovered = recovery.confirm(true).unwrap();
        fs::write(
            path,
            canonical_json(&response::recover(&recovered.response)).unwrap(),
        )
        .unwrap();
        return;
    }
    let mut runtime = ata_runtime::open(project, config).unwrap();
    let api = runtime.api();
    let approve = env::var("ATA_TRANSCRIPT_APPROVE").unwrap().parse().unwrap();
    let reviewed = api
        .proposal(ProposalRequest {
            proposal: proposal.clone(),
        })
        .unwrap();
    let decision = api
        .decide(DecideRequest {
            proposal,
            proposal_digest: reviewed.proposal_digest,
            approve,
        })
        .unwrap();
    fs::write(path, canonical_json(&response::decide(&decision)).unwrap()).unwrap();
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    parse_strict(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

fn check_exit(output: &Output, exit: i64, location: &str) {
    assert_eq!(
        output.status.code().map(i64::from),
        Some(exit),
        "{location}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check_cli_output<'a>(output: &'a Output, exit: i64, location: &str) -> &'a str {
    check_exit(output, exit, location);
    let bytes = if exit == 2 && output.stdout.is_empty() {
        &output.stderr
    } else {
        assert!(
            output.stderr.is_empty(),
            "{location}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        &output.stdout
    };
    std::str::from_utf8(bytes).unwrap()
}

fn compare(expected: &Value, actual: &Value, vars: &BTreeMap<String, String>, location: &str) {
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            assert_eq!(actual.len(), expected.len(), "{location}: {actual:?}");
            for (key, value) in expected {
                let field = actual
                    .get(key)
                    .unwrap_or_else(|| panic!("{location}: missing field {key:?}"));
                compare(value, field, vars, &format!("{location}.{key}"));
            }
        }
        (Value::String(expected), Value::Array(actual)) if expected == "$messages" => {
            let messages = actual
                .iter()
                .all(|m| m.as_str().is_some_and(|m| !m.is_empty()));
            assert!(
                !actual.is_empty() && messages,
                "{location}: expected $messages, got {actual:?}"
            );
        }
        (Value::Array(expected), Value::Array(actual)) => {
            assert_eq!(actual.len(), expected.len(), "{location}: {actual:?}");
            for (index, (expected, actual)) in expected.iter().zip(actual).enumerate() {
                compare(expected, actual, vars, &format!("{location}[{index}]"));
            }
        }
        (Value::String(expected), Value::String(actual)) => {
            let matches = match expected.as_str() {
                "$digest" => actual
                    .strip_prefix("sha256:")
                    .is_some_and(|hex| lowercase_hex(hex, 64)),
                "$project_id" => lowercase_hex(actual, 32),
                "$timestamp" => actual.ends_with('Z') && actual.parse::<jiff::Timestamp>().is_ok(),
                "$message" => !actual.is_empty(),
                _ => actual == &expand(expected, vars),
            };
            assert!(matches, "{location}: expected {expected:?}, got {actual:?}");
        }
        _ => assert_eq!(actual, expected, "{location}"),
    }
}

fn lowercase_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn expand(input: &str, vars: &BTreeMap<String, String>) -> String {
    let mut text = String::new();
    let mut rest = input;
    while let Some((prefix, suffix)) = rest.split_once("${") {
        text.push_str(prefix);
        let (key, suffix) = suffix
            .split_once('}')
            .expect("unterminated transcript reference");
        let value = if let Some(key) = key.strip_suffix(":hex") {
            vars[key]
                .strip_prefix("sha256:")
                .expect("expected digest reference")
        } else {
            &vars[key]
        };
        text.push_str(value);
        rest = suffix;
    }
    text.push_str(rest);
    text
}

/// Expand `${name}` references in every string leaf of a written file.
fn expand_strings(value: &Value, vars: &BTreeMap<String, String>) -> Value {
    match value {
        Value::String(text) => Value::String(expand(text, vars)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| expand_strings(v, vars)).collect())
        }
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(k, v)| (k.clone(), expand_strings(v, vars)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn edit_file(
    root: &Path,
    edit: &Value,
    vars: &BTreeMap<String, String>,
    snapshots: &mut BTreeMap<String, Vec<u8>>,
) {
    let path = PathBuf::from(expand(edit["path"].as_str().unwrap(), vars));
    assert!(
        path.components()
            .all(|part| matches!(part, Component::Normal(_))),
        "unsafe transcript path: {path:?}"
    );
    let path = root.join(path);
    let (action, value) = edit
        .as_object()
        .unwrap()
        .iter()
        .find(|(key, _)| key.as_str() != "path")
        .expect("missing file action");
    assert_eq!(
        edit.as_object().unwrap().len(),
        2,
        "one file action at a time"
    );
    match action.as_str() {
        "write" => {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, canonical_json(&expand_strings(value, vars)).unwrap()).unwrap();
        }
        "write_text" => {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, expand(value.as_str().unwrap(), vars)).unwrap();
        }
        "append" => {
            let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(value.as_str().unwrap().as_bytes()).unwrap();
        }
        "drop_last_line" => {
            assert_eq!(value, true);
            let mut text = fs::read(path.as_path()).unwrap();
            assert_eq!(text.pop(), Some(b'\n'));
            let end = text
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |index| index + 1);
            fs::write(path, &text[..end]).unwrap();
        }
        "save" => assert!(
            snapshots
                .insert(value.as_str().unwrap().to_owned(), fs::read(path).unwrap())
                .is_none()
        ),
        "restore" => fs::write(path, &snapshots[value.as_str().unwrap()]).unwrap(),
        _ => panic!("unknown file action {action:?}"),
    }
}
