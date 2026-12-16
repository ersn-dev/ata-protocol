//! Migrate a small command-line program with the shipped `command` driver, named by both sides
//! of an ad-hoc manifest as the host command `["ata", "driver", "command"]`.

use std::{fmt::Write as _, fs, path::Path, process::Command};

use ata_types::{
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
};
use tempfile::TempDir;

const ORIGINAL: &str = r#"import os, sys
args = sys.argv[1:]
if not args:
    sys.stderr.write("usage: greet NAME\n")
    sys.exit(2)
if args == ["--show"]:
    sys.stdout.write(open("greeting.txt").read())
    sys.exit(0)
text = os.environ.get("GREETING", "hello") + " " + " ".join(args) + sys.stdin.read() + "\n"
open("greeting.txt", "w").write(text)
sys.stdout.write(text)
"#;

const PORT: &str = r#"from os import environ
from pathlib import Path
from sys import argv, exit, stderr, stdin, stdout

def main(params):
    store = Path("greeting.txt")
    if len(params) == 0:
        print("usage: greet NAME", file=stderr)
        exit(2)
    if len(params) == 1 and params[0] == "--show":
        stdout.write(store.read_text())
        return
    prefix = environ.get("GREETING", "hello")
    line = f"{prefix} {' '.join(params)}{stdin.read()}\n"
    store.write_text(line)
    stdout.write(line)

main(argv[1:])
"#;

const COMPONENTS: [&str; 4] = ["stdout", "stderr", "exit_code", "files"];

fn run(args: &[&str]) -> Value {
    json!({"action": "run", "input": {"$map": [["args", args]]}})
}

fn pool() -> String {
    let bodies = [
        json!({"steps": [run(&["world"])], "points": {"done": {"after_step": 0, "components": COMPONENTS}}}),
        json!({"steps": [run(&[])], "points": {"done": {"after_step": 0, "components": COMPONENTS}}}),
        json!({
            "steps": [{"action": "run", "input": {"$map": [
                ["args", ["ata"]],
                ["stdin", {"$bytes": "IHRlYW0="}],
                ["env", {"$map": [["GREETING", "hi"]]}],
            ]}}],
            "points": {"done": {"after_step": 0, "components": COMPONENTS}},
        }),
        json!({
            "steps": [run(&["one"]), run(&["--show"])],
            "points": {
                "written": {"after_step": 0, "components": ["files"]},
                "shown": {"after_step": 1, "components": ["stdout", "exit_code"]},
            },
        }),
    ];
    let mut pool = String::new();
    for body in bodies {
        let scenario = Scenario::from_body(body).unwrap();
        writeln!(pool, "{}", canonical_json(&scenario.to_json()).unwrap()).unwrap();
    }
    pool
}

fn driver(execution: &str, files: &[&str], artifacts: Option<&[&str]>, program: Value) -> Value {
    let mut obj = json!({
        "name": "command", "version": "0.1.0", "execution": execution,
        "command": ["ata", "driver", "command"], "files": files,
        "slots": {
            "program": ["python3", program],
            "output_files": ["greeting.txt"],
            "observations": COMPONENTS,
        },
    });
    if let Some(artifacts) = artifacts {
        obj["inputs"] = json!({"artifacts": artifacts});
    }
    obj
}

struct Fixture {
    project: TempDir,
    config: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let project = tempfile::tempdir().unwrap();
        fs::create_dir_all(project.path().join("src")).unwrap();
        fs::write(project.path().join("src/greet.py"), ORIGINAL).unwrap();
        let config = tempfile::tempdir().unwrap();
        // No tool code: default operations and the shipped driver. The original runs as a batch
        // using a file binding, the target step by step using a prepared artifact binding.
        let manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "greet",
            "version": "0.1.0",
            "operations": {
                "discover": {"mode": "default", "command": ["ata", "operation", "discover"]},
            },
            "sources": {"python": {"driver": driver("batch", &["original"], None, json!({"file": "original"}))}},
            "targets": {"python": {
                "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
                    "slots": {"artifacts": {"target": "greet.py"}, "target_artifact": "target"}},
                "driver": driver("sequence", &[], Some(&["target"]), json!({"artifact": "target"})),
            }},
            "files": {"pool": "pool.jsonl", "original": "src/greet.py"},
            "original_files": {"greet": "src/greet.py"},
            "scenario_pools": {"greet": "pool"},
        });
        fs::write(
            project.path().join("ata-tool.json"),
            canonical_json(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(project.path().join("pool.jsonl"), pool()).unwrap();
        Self { project, config }
    }

    fn ata(&self, args: &[&str], exit: i32) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_ata"))
            .arg("--json")
            .args(args)
            .current_dir(self.project.path())
            .env("XDG_DATA_HOME", self.config.path())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let text = if exit == 2 {
            output.stderr
        } else {
            output.stdout
        };
        parse_strict(std::str::from_utf8(&text).unwrap()).unwrap()
    }

    fn target(&self, program: &str) {
        let workspace = self.project.path().join("migrated");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("greet.py"), program).unwrap();
    }
}

fn difference_paths(value: &Value, paths: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::Array(differences)) = object.get("differences") {
                for difference in differences {
                    paths.push(difference["path"].as_str().unwrap().to_owned());
                }
            }
            object.values().for_each(|v| difference_paths(v, paths));
        }
        Value::Array(items) => items.iter().for_each(|v| difference_paths(v, paths)),
        _ => {}
    }
}

#[test]
fn command_driver_gates_a_program_port() {
    let fixture = Fixture::new();
    fixture.target(PORT);
    fixture.ata(
        &[
            "init",
            "--manifest",
            "ata-tool.json",
            "--workspace",
            "migrated",
        ],
        0,
    );
    assert_eq!(
        fixture.ata(&["discover"], 0)["units"],
        json!([{"id": "greet", "source": "python"}])
    );
    assert_eq!(fixture.ata(&["record"], 0)["recorded"][0]["unit"], "greet");

    let gate = fixture.ata(&["gate", "greet"], 0);
    assert_eq!(gate["event"]["passed"], true, "{gate}");
    assert!(
        gate["event"]["counts"]["match"].as_u64().unwrap_or(0) >= 5
            && gate["event"]["counts"].as_object().unwrap().len() == 1,
        "{gate}"
    );

    // A defective target: a different greeting and usage exit status.
    fixture.target(
        &PORT
            .replace("exit(2)", "exit(1)")
            .replace("\"hello\"", "\"Hello\""),
    );
    let gate = fixture.ata(&["gate", "greet"], 1);
    assert_eq!(gate["event"]["passed"], false, "{gate}");
    let mut paths = Vec::new();
    difference_paths(&gate, &mut paths);
    for expected in ["done:$.stdout", "done:$.exit_code"] {
        assert!(paths.iter().any(|path| path == expected), "{paths:?}");
    }
}

#[test]
fn driver_subcommand_needs_no_session() {
    let output = Command::new(env!("CARGO_BIN_EXE_ata"))
        .args(["--project", "/nonexistent", "driver", "command"])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    // End of input without `shutdown`: no reply and a failure exit, but no session error.
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}
