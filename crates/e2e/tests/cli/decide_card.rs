//! What the card of `ata decide` shows of the differences that a proposal covers.

#![cfg(unix)]

use std::{fs, process::Command};

use ata_runtime::RuntimeConfig;
use ata_testkit::{INC_PROGRAM, fake_project, install_test_tool, turn_sealed_inputs_off};
use ata_types::{
    api::{AgentKernelApi as _, UnitRequest},
    json::serde_json::{Value, json},
};

use super::start::{Project, RIGHT};

/// Adds one to each result and words the refusal of a negative amount differently.
fn wrong() -> String {
    RIGHT
        .replace("* value)", "* value + 1)")
        .replace("\"negative amount\"", "\"negative\"")
}

/// A migration whose new program differs in stdout on two inputs and in stderr on one.
fn differing() -> Project {
    let project = Project::new();
    project.write(
        "inputs.jsonl",
        "{\"args\":[\"2\"]}\n{\"args\":[\"7\"]}\n{\"args\":[\"-1\"]}\n",
    );
    project.write("port/new.py", &wrong());
    project.start(&[], 0);
    project
}

/// Propose a contract with `rules` and compare settings, and return the id.
fn propose(project: &Project, key_order: bool, rules: Value) -> String {
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "main",
        "revision": 1,
        "compare": {"key_order": key_order, "messages": true},
        "rules": rules,
    });
    project.write("contract.json", &contract.to_string());
    let args = ["propose", "main", "--contract", "contract.json"];
    let reply = project.ata(&[&args[..], &["--reason", "new numbers"]].concat(), 0);
    reply["proposal"]["id"].as_str().unwrap().to_owned()
}

fn rules() -> Value {
    json!({
        "more": {"category": "may-differ", "selector": {"path": "end:$.stdout"}},
        "words": {"category": "excluded", "selector": {"path": "end:$.stderr"}},
    })
}

/// The screen of `ata decide` when the person leaves every proposal waiting.
fn card(project: &Project) -> String {
    let output = ata_testkit::run_in_terminal(&project.command(&["decide"]), "\n\n\n");
    let screen = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{screen}");
    screen
}

#[track_caller]
fn has(screen: &str, parts: &[&str]) {
    for part in parts {
        assert!(screen.contains(part), "{part}: {screen}");
    }
}

#[track_caller]
fn has_not(screen: &str, parts: &[&str]) {
    for part in parts {
        assert!(!screen.contains(part), "{part}: {screen}");
    }
}

#[test]
fn each_rule_has_a_count_and_an_example_from_the_last_check() {
    let project = differing();
    let id = propose(&project, true, rules());
    let before = card(&project);
    has(
        &before,
        &[
            "Reason given by the proposer, not checked: \"new numbers\"",
            "No final check has run yet",
            "`ata --final`",
            "Rule \"more\" covers stdout\n",
        ],
    );
    has_not(&before, &["Input:", "difference on"]);

    project.ata(&["--final"], 1);
    let shown = card(&project);
    has(
        &shown,
        &[
            "Seen by the last final check. Hidden inputs are not counted.",
            "Rule \"more\" covers stdout: a difference on 2 inputs\n    Input: {\"args\":[\"",
            "Rule \"words\" covers stderr: a difference on 1 input\n    Input: {\"args\":[\"-1\"]}\n    Old stderr: negative amount\\n\n    New stderr: negative\\n\n",
        ],
    );
    assert!(
        shown.contains("Old stdout: 6\\n\n    New stdout: 7\\n")
            || shown.contains("Old stdout: 21\\n\n    New stdout: 22\\n"),
        "{shown}"
    );

    // The one-proposal prompt shows the same.
    let typed = format!("{id}\n");
    let command = project.command(&["decide", &id, "--reject"]);
    let output = ata_testkit::run_in_terminal(&command, &typed);
    let one = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{one}");
    has(&one, &["a difference on 2 inputs", "New stderr: negative"]);
}

#[test]
fn text_with_line_breaks_is_shown_as_lines_and_cut() {
    let project = Project::new();
    let program = |word: &str, last: &str| {
        format!(
            "import sys\nprint(\"total\\n{word}\\x1b[31m\\nend\")\nfor n in range(1, 13):\n    print(\"row\", n if n < 10 else \"{last}\" + str(n), file=sys.stderr)\n"
        )
    };
    project.write("src/old.py", &program("six", ""));
    project.write("port/new.py", &program("seven", "x"));
    project.write("inputs.jsonl", "{\"args\":[\"2\"]}\n");
    project.start(&[], 0);
    project.ata(&["--final"], 1);
    propose(&project, true, rules());
    let shown = card(&project);
    has(
        &shown,
        &[
            "    Old stdout:\n      | total\n      | six\\u{1b}[31m\n      | end\n    New stdout:\n      | total\n      | seven\\u{1b}[31m\n",
            // The first difference is far down: the lines around it are shown, the rest counted.
            "    Old stderr:\n      … 8 lines before\n      | row 9\n      | row 10\n",
            "      | row x10\n",
        ],
    );
    has_not(&shown, &["\x1b", "row 1\n"]);
}

#[test]
fn an_example_from_before_a_change_says_so_and_nothing_runs() {
    let project = differing();
    project.ata(&["--final"], 1);
    let marker = project.path("ran");
    let marking = format!("open({:?}, \"w\").close()\n{}", marker, wrong());
    project.write("port/new.py", &marking);
    propose(&project, false, rules());
    let log = project.read(".ata/log.jsonl");
    let shown = card(&project);
    has(
        &shown,
        &[
            "from before the last change",
            "a difference on 2 inputs",
            "No longer compared: the order of map keys\n    The report cannot show this for each input, so there is no example.",
        ],
    );
    assert!(!marker.exists(), "{shown}");
    assert_eq!(project.read(".ata/log.jsonl"), log);
}

#[test]
fn an_input_hidden_since_the_check_is_not_shown_or_counted() {
    let project = differing();
    project.ata(&["--final"], 1);
    project.write(
        "policy.json",
        &json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "main",
            "revision": 1,
            "hidden_count": 1,
        })
        .to_string(),
    );
    let args = ["propose", "main", "--policy", "policy.json"];
    let reply = project.ata(&[&args[..], &["--reason", "hide one"]].concat(), 0);
    let id = reply["proposal"]["id"].as_str().unwrap();
    let command = project.command(&["decide", id, "--approve"]);
    let output = ata_testkit::run_in_terminal(&command, &format!("{id}\n"));
    assert_eq!(output.status.code(), Some(0), "{output:?}");

    propose(&project, true, rules());
    let withheld = card(&project);
    has(&withheld, &["The inputs are withheld"]);
    has_not(&withheld, &["Input:", "difference on", "negative"]);
}

#[test]
fn hidden_inputs_are_left_out_of_the_count_and_the_example() {
    // A recording from a pool, since only such inputs can be hidden.
    let project = fake_project(INC_PROGRAM);
    let config = tempfile::tempdir().unwrap();
    let numbers = [11, 22, 33, 44, 55];
    let tool = install_test_tool(config.path().join("inc-fixture"), &numbers, &["result"]);
    turn_sealed_inputs_off(&tool);
    let command = |args: &[&str]| {
        let mut command = Command::new(ata_testkit::ata_bin());
        command
            .args(args)
            .current_dir(project.path())
            .env("ATA_MANIFEST_PATH", &tool)
            .env("ATA_AUTHORITY_DIR", config.path().join("authority"));
        command
    };
    let run = |args: &[&str], exit: i32| {
        let output = command(args).output().unwrap();
        assert_eq!(output.status.code(), Some(exit), "{args:?}: {output:?}");
    };
    let person = |args: &[&str], typed: &str| {
        let output = ata_testkit::run_in_terminal(&command(args), typed);
        let screen = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{screen}");
        screen
    };

    run(
        &[
            "start",
            "--manifest",
            "inc-fixture",
            "--workspace",
            "migrated",
        ],
        0,
    );
    let write = |path: &str, text: &str| {
        let path = project.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "migrated/subject.py",
        &INC_PROGRAM.replace("n + 1", "n + 2"),
    );
    run(&["--final"], 1);
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {"more": {"category": "may-differ", "selector": {"path": "after-call:$.result.ok"}}},
    });
    write("contract.json", &contract.to_string());
    run(
        &[
            "propose",
            "inc",
            "--contract",
            "contract.json",
            "--reason",
            "r",
        ],
        0,
    );
    let before = person(&["decide"], "\n");
    has(&before, &["a difference on 5 inputs"]);

    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "inc",
        "revision": 1,
        "hidden_count": 2,
        "sealed": {"batch_size": 0},
    });
    write("policy.json", &policy.to_string());
    run(
        &[
            "propose",
            "inc",
            "--policy",
            "policy.json",
            "--reason",
            "hide",
        ],
        0,
    );
    // p-1 is the contract, p-2 the policy.
    person(&["decide", "p-2", "--approve"], "p-2\n");
    run(&["--final"], 1);

    let runtime_config = RuntimeConfig {
        tool_roots: vec![config.path().to_path_buf()],
        authority_dir: Some(config.path().join("authority")),
        ..RuntimeConfig::default()
    };
    let visible: Vec<String> =
        ata_runtime::open_agent(project.path().to_path_buf(), runtime_config)
            .unwrap()
            .agent_inputs(UnitRequest { unit: "inc".into() })
            .unwrap()
            .scenarios
            .iter()
            .map(|scenario| scenario.body.to_string())
            .collect();
    assert_eq!(visible.len(), 3);
    let shown = person(&["decide"], "\n");
    has(&shown, &["a difference on 3 inputs", "Input: "]);
    for number in numbers {
        if !visible
            .iter()
            .any(|body| body.contains(&format!("[{number}]")))
        {
            let input = format!("[{number}]");
            let old = format!("Old return value: {}", number + 1);
            has_not(&shown, &[&input, &old]);
        }
    }
}

#[test]
fn with_a_build_step_the_card_says_that_it_cannot_tell() {
    let project = Project::new();
    fs::remove_dir_all(project.path("port")).unwrap();
    let builds = project.path("builds");
    project.write("port/new.txt", &wrong());
    project.write(
        "port/build.py",
        &format!(
            "import os, shutil\nopen({builds:?}, 'a').write('x')\nos.makedirs('out', exist_ok=True)\nshutil.copy('new.txt', 'out/new.py')\n"
        ),
    );
    let start = [
        "start",
        "--old",
        "python3 src/old.py",
        "--new",
        "python3 port/out/new.py",
        "--build",
        "python3 build.py",
        "--shared",
        "data",
        "--inputs",
        "inputs.jsonl",
    ];
    project.ata(&start, 0);
    project.ata(&["--final"], 1);
    propose(&project, true, rules());
    let built = fs::read_to_string(&builds).unwrap();
    let shown = card(&project);
    has(
        &shown,
        &[
            "ATA builds nothing here, so it cannot tell whether the new program changed since; `ata --final` can.",
            "Rule \"more\" covers stdout: a difference on ",
        ],
    );
    has_not(&shown, &["before the last change"]);
    assert_eq!(fs::read_to_string(&builds).unwrap(), built);
}
