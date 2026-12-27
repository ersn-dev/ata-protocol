//! Migrate a program that reads project files with the shipped `command` driver: both programs
//! run in copies of the files that the manifest names (tool protocol §2.1, data model §2.7).

use std::{fmt::Write as _, fs, path::Path, process::Command};

use ata_types::{
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
};
use tempfile::TempDir;

const OLD: &str = r#"import os, sys
from helper import rate
try:
    amount = int(sys.argv[1])
except (IndexError, ValueError):
    sys.exit("not a number")
if amount < 0:
    sys.exit("negative")
with open("data/log.txt", "a") as log:
    log.write(str(amount) + "\n")
print(amount * rate(), open("data/log.txt").read().count("\n"))
"#;

const HELPER: &str = r#"def rate():
    return int(open("data/rate.txt").read())
"#;

/// Starts through `env`, so it needs `PATH`, and matches the old program's behavior.
const NEW: &str = r#"#!/usr/bin/env python3
import sys
try:
    value = int(sys.argv[1])
except (IndexError, ValueError):
    print("not a number", file=sys.stderr)
    sys.exit(1)
if value < 0:
    print("negative", file=sys.stderr)
    sys.exit(1)
rate = int(open("data/rate.txt").read())
open("data/log.txt", "a").write(f"{value}\n")
print(value * rate, len(open("data/log.txt").readlines()))
"#;

const INPUTS: &str = "{\"args\":[\"1\"]}\n{\"args\":[\"2\"]}\n{\"args\":[\"-1\"]}\n";

struct Project {
    root: TempDir,
    config: TempDir,
}

impl Project {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["src", "data", "port", "tool"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let project = Self {
            root,
            config: tempfile::tempdir().unwrap(),
        };
        project.write("src/old.py", OLD);
        project.write("src/helper.py", HELPER);
        project.write("data/rate.txt", "3");
        project.write("data/log.txt", "");
        project.write("inputs.jsonl", INPUTS);
        project.new_program(NEW);
        let mut pool = String::new();
        for amount in ["1", "2", "-1"] {
            let body = json!({
                "steps": [{"action": "run", "input": {"$map": [["args", [amount]]]}}],
                "points": {"end": {"after_step": 0, "components": ["stdout", "exit_code", "files"]}},
            });
            let scenario = Scenario::from_body(body).unwrap().to_json();
            writeln!(pool, "{}", canonical_json(&scenario).unwrap()).unwrap();
        }
        project.write("tool/pool.jsonl", &pool);
        project.manifest(json!({"data": "data"}));
        project
    }

    fn write(&self, path: &str, content: &str) {
        fs::write(self.root.path().join(path), content).unwrap();
    }

    fn new_program(&self, content: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        self.write("port/app", content);
        let program = self.root.path().join("port/app");
        fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn manifest(&self, shared: Value) {
        let driver = |inputs: Value, program: Value, run_files: Value| {
            json!({
                "name": "command", "version": "0.1.0", "execution": "batch",
                "command": ["ata", "driver", "command"], "files": [], "inputs": inputs,
                "slots": {
                    "program": program, "run_files": run_files, "pass_env": ["PATH"],
                    "output_files": ["data/log.txt"],
                    "observations": ["stdout", "exit_code", "files"],
                },
            })
        };
        let manifest = json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "rates",
            "version": "0.1.0",
            "operations": {"discover": {"mode": "default", "command": ["ata", "operation", "discover"]}},
            "sources": {"old": {"driver": driver(
                json!({"original_files": ["old"], "shared_files": ["data"]}),
                json!(["python3", "src/old.py"]),
                json!({"src": {"original_file": "old"}, "data": {"shared_file": "data"}}),
            )}},
            "targets": {"new": {
                "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
                    "slots": {"artifacts": {"port": "."}}},
                "driver": driver(
                    json!({"artifacts": ["port"], "shared_files": ["data"]}),
                    json!([{"run_file": "port/app"}]),
                    json!({"port": {"artifact": "port"}, "data": {"shared_file": "data"}}),
                ),
            }},
            "files": {"pool": "pool.jsonl"},
            "original_files": {"old": "src"},
            "shared_files": shared,
            "ignored_names": ["__pycache__"],
            "scenario_pools": {"rates": "pool"},
        });
        self.write("tool/ata-tool.json", &canonical_json(&manifest).unwrap());
    }

    fn ata(&self, args: &[&str], exit: i32) -> Value {
        let output = Command::new(ata_testkit::ata_bin())
            .arg("--json")
            .args(args)
            .current_dir(self.root.path())
            .env("XDG_DATA_HOME", self.config.path())
            .output()
            .unwrap();
        let (stdout, stderr) = (&output.stdout, &output.stderr);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(stdout),
            String::from_utf8_lossy(stderr)
        );
        let text = if stdout.is_empty() { stderr } else { stdout };
        parse_strict(std::str::from_utf8(text).unwrap()).unwrap()
    }

    fn start_manifest(&self, extra: &[&str], exit: i32) -> Value {
        let base = [
            "start",
            "--manifest",
            "tool/ata-tool.json",
            "--workspace",
            "port",
        ];
        self.ata(&[&base[..], extra].concat(), exit)
    }

    fn start_commands(&self, extra: &[&str], exit: i32) -> Value {
        let base = [
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "port/app",
            "--shared",
            "data",
            "--inputs",
            "inputs.jsonl",
        ];
        self.ata(&[&base[..], extra].concat(), exit)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.path().join(path)).unwrap()
    }
}

#[test]
fn programs_read_named_project_files_and_leave_the_project_alone() {
    let project = Project::new();
    project.start_commands(&[], 0);
    let gate = project.ata(&["gate", "main"], 0);
    assert_eq!(gate["event"]["passed"], true, "{gate}");
    // Every scenario found an empty log, and none wrote into the project.
    assert_eq!(project.read("data/log.txt"), "");
    assert!(!project.root.path().join("src/__pycache__").exists());

    project.new_program(&NEW.replace("value * rate", "value * 3 + 1"));
    let gate = project.ata(&["gate", "main"], 1);
    assert_eq!(gate["event"]["passed"], false, "{gate}");

    // A file that only the new program writes is caught by `changed_files`.
    project.new_program(&format!(
        "{NEW}open(\"only-new.txt\", \"w\").write(\"x\\n\")\n"
    ));
    let gate = project.ata(&["gate", "main"], 1);
    assert_eq!(gate["event"]["passed"], false, "{gate}");
}

#[test]
fn a_new_program_that_calls_the_old_one_fails() {
    let project = Project::new();
    project.new_program(
        "#!/usr/bin/env python3\nimport runpy, sys\nsys.path.insert(0, 'src')\nrunpy.run_path('src/old.py')\n",
    );
    project.start_commands(&["--no-seal"], 0);
    project.ata(&["compare", "main"], 1);
}

#[test]
fn changed_project_files_invalidate_the_recording_and_caches_do_not() {
    let project = Project::new();
    project.start_manifest(&["--no-seal"], 0);
    fs::create_dir(project.root.path().join("src/__pycache__")).unwrap();
    project.write("src/__pycache__/helper.pyc", "x");
    project.ata(&["compare", "rates"], 0);
    let again = project.ata(&["start", "--again", "--no-seal"], 0);
    assert_eq!(again["recording"]["unchanged"], json!(["rates"]), "{again}");

    for (path, changed) in [("data/rate.txt", "4"), ("src/helper.py", "# new\n")] {
        let before = project.read(path);
        let content = if path == "src/helper.py" {
            format!("{changed}{before}")
        } else {
            changed.to_owned()
        };
        project.write(path, &content);
        let record = project.ata(&["start", "--again", "--no-seal"], 2);
        assert_eq!(
            record["recording"]["pending"][0]["unit"], "rates",
            "{path}: {record}"
        );
        project.write(path, &before);
    }
}

#[test]
fn a_shared_path_that_holds_the_old_program_is_refused() {
    let project = Project::new();
    for shared in ["src", "src/helper.py", "port"] {
        project.manifest(json!({"data": "data", "more": shared}));
        let refused = project.start_manifest(&["--no-seal"], 2);
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains(shared), "{message}");
        assert!(!Path::new(&project.root.path().join(".ata/session.json")).exists());
    }
}
