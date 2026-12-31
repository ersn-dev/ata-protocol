//! The tool-use log and its section in the final report.

use std::{collections::BTreeMap, fs, process::Stdio};

use ata_types::json::{
    canonical_json, parse_strict,
    serde_json::{Value, json},
};

use super::start::{Project, RIGHT};

const LOG: &str = ".ata/work/tools.jsonl";

impl Project {
    fn log(&self) -> Vec<Value> {
        let text = self.read(LOG);
        assert!(text.ends_with('\n'), "{text}");
        text.lines()
            .map(|line| parse_strict(line).unwrap())
            .collect()
    }

    /// Command, unit and outcome of every line.
    fn logged(&self) -> Vec<(String, Value, String)> {
        let lines = self.log().into_iter();
        lines
            .map(|line| {
                let members: Vec<_> = line.as_object().unwrap().keys().cloned().collect();
                assert_eq!(members, ["at", "command", "outcome", "unit"], "{line}");
                assert!(line["at"].as_str().unwrap().ends_with('Z'), "{line}");
                (
                    line["command"].as_str().unwrap().to_owned(),
                    line["unit"].clone(),
                    line["outcome"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn exit(&self, args: &[&str]) -> i32 {
        self.command(args).output().unwrap().status.code().unwrap()
    }
}

/// A wrong program that the recorded inputs catch.
fn wrong() -> String {
    RIGHT.replace("* value", "* value + 1")
}

#[test]
fn each_finished_command_adds_one_line_without_arguments_or_values() {
    let project = Project::new();
    // Nothing is set up, so nothing is written.
    project.exit(&[]);
    project.exit(&["diff"]);
    assert!(!project.path(".ata").exists());

    let started = project
        .command(&[
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
        ])
        .args([
            "--shared",
            "data",
            "--inputs",
            "inputs.jsonl",
            "--pass-env",
            "SECRET_NAME",
        ])
        .env("SECRET_NAME", "secret-value")
        .output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");
    project.write("port/new.py", &wrong());
    assert_eq!(project.exit(&["diff", "--extra", "0"]), 1);
    project.write("more.jsonl", "{\"args\":[\"31337\"]}\n");
    assert_eq!(project.exit(&["add", "more.jsonl"]), 0);
    assert_eq!(project.exit(&["add", "no-such-file.jsonl"]), 2);
    assert_eq!(project.exit(&["inputs"]), 0);
    assert_eq!(project.exit(&[]), 0);
    assert_eq!(project.exit(&["--final"]), 1);

    let line = |command: &str, unit: Option<&str>, outcome: &str| {
        (command.to_owned(), json!(unit), outcome.to_owned())
    };
    let main = Some("main");
    assert_eq!(
        project.logged(),
        [
            line("ata start", main, "ok"),
            line("ata diff", main, "failed"),
            line("ata add", main, "ok"),
            line("ata add", None, "error"),
            line("ata inputs", main, "ok"),
            line("ata", None, "ok"),
            line("ata --final", main, "failed"),
        ]
    );
    let text = project.read(LOG);
    for private in [
        "python",
        "old.py",
        "new.py",
        "jsonl\"",
        "31337",
        "SECRET",
        "secret-value",
        "data",
    ] {
        assert!(!text.contains(private), "{private}: {text}");
    }
}

#[test]
fn commands_that_finish_at_the_same_time_leave_whole_lines() {
    let project = Project::new();
    project.start(&[], 0);
    let children: Vec<_> = (0..24)
        .map(|_| {
            let mut command = project.command(&["add", "no-such-file.jsonl"]);
            command.stdout(Stdio::null()).stderr(Stdio::null());
            command.spawn().unwrap()
        })
        .collect();
    for mut child in children {
        assert_eq!(child.wait().unwrap().code(), Some(2));
    }
    let lines = project.logged();
    assert_eq!(lines.len(), 25, "{lines:?}");
}

#[test]
fn a_log_that_cannot_be_written_changes_no_answer_and_no_exit_code() {
    let project = Project::new();
    project.start(&[], 0);
    project.write("port/new.py", &wrong());
    let wrong_answer = project.ata(&["diff", "--extra", "0"], 1);
    fs::remove_file(project.path(LOG)).unwrap();
    fs::create_dir(project.path(LOG)).unwrap();

    assert_eq!(project.ata(&["diff", "--extra", "0"], 1), wrong_answer);
    project.write("port/new.py", RIGHT);
    project.ata(&["diff", "--extra", "0"], 0);
    let report = project.ata(&["--final"], 0);
    assert_eq!(report["end_state"], "done");
    assert!(report.get("tool_use").is_none(), "{report}");
    let output = project.command(&["--final"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn the_final_report_sums_up_the_log_and_names_what_was_added() {
    let project = Project::new();
    project.start(&[], 0);
    project.write("port/new.py", &wrong());
    assert_eq!(project.exit(&["--final"]), 1);
    assert_eq!(project.exit(&["diff", "--extra", "0"]), 1);
    assert_eq!(project.exit(&["diff", "--extra", "0"]), 1);
    project.write("port/new.py", RIGHT);
    project.write(
        "gen.py",
        "import json, sys\nfor n in range(int(sys.argv[-1])):\n    print(json.dumps({'args': [str(n)]}))\n",
    );
    project.ata(&["add", "python3 gen.py", "--as", "generator"], 0);
    assert_eq!(project.exit(&["add", "no-such-file.jsonl"]), 2);

    let report = project.ata(&["--final"], 0);
    let tools = &report["tool_use"];
    assert_eq!(tools["protected"], false, "{report}");
    let commands: BTreeMap<_, _> = tools["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let count = |member: &str| entry[member].as_u64().unwrap();
            let counts = (count("runs"), count("failed"), count("errors"));
            (entry["command"].as_str().unwrap(), counts)
        })
        .collect();
    let expected = BTreeMap::from([
        ("ata start", (1, 0, 0)),
        ("ata add", (2, 0, 1)),
        ("ata diff", (2, 2, 0)),
        ("ata --final", (1, 1, 0)),
    ]);
    assert_eq!(commands, expected, "{report}");
    let after = &tools["after_failed_checks"];
    assert_eq!(after.as_array().unwrap().len(), 1, "{after}");
    assert_eq!(after[0]["unit"], "main");
    assert_eq!(
        after[0]["then"],
        json!([{"command": "ata add", "runs": 2}, {"command": "ata diff", "runs": 2}])
    );
    assert_eq!(
        tools["added"],
        json!([{"kind": "generator", "name": "python3 gen.py"}])
    );

    let output = project.command(&["--final"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "not protected",
        "ata diff: 2 runs, 2 found a problem",
        "ata add: 2 runs, 1 stopped with an error",
        "ata add 2, ata diff 2, ata --final 1",
        "Added to this project",
        "generator: python3 gen.py",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(!text.contains("31337"), "{text}");
}

#[test]
fn checkers_and_drivers_that_bind_files_are_named_as_added() {
    let project = Project::new();
    project.start(&[], 0);
    let mut manifest = parse_strict(&project.read("ata/ata-manifest.json")).unwrap();
    manifest["targets"]["new"]["files"] = json!({"checker": "checker.py"});
    manifest["targets"]["new"]["driver"]["files"] = json!(["checker"]);
    manifest["targets"]["new"]["checkers"] = json!({
        "my_check": {
            "version": "1.0.0",
            "command": ["python3", {"file": "checker"}],
            "files": ["checker"],
        }
    });
    project.write(
        "ata/ata-manifest.json",
        &(canonical_json(&manifest).unwrap() + "\n"),
    );
    project.write(
        "ata/checker.py",
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'c', 'status': 'fail'}}))\n",
    );
    project.replace_snapshot();

    let report = project.ata(&["--final"], 1);
    assert_eq!(
        report["tool_use"]["added"],
        json!([
            {"kind": "driver", "name": "command"},
            {"kind": "checker", "name": "my_check"},
        ]),
        "{report}"
    );
}
