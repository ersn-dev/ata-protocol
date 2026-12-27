//! `ata start` after `ata recover` on a migration set up from two commands.

#![cfg(unix)]

use ata_types::{decisions::DecisionMode, json::serde_json::Value};

use super::start::{Project, RIGHT};

const NEXT: &str = "ata start --inputs FILE";

/// Cut the last line off the log, so that the history is no longer trusted.
fn lose_trust(project: &Project) {
    let log = project.read(".ata/log.jsonl");
    let mut lines: Vec<&str> = log.lines().collect();
    lines.pop();
    project.write(".ata/log.jsonl", &format!("{}\n", lines.join("\n")));
}

/// `ata recover`, confirmed in a terminal; what it showed.
fn recover(project: &Project) -> String {
    let output = ata_testkit::run_in_terminal(&project.command(&["recover"]), "recover\n");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{shown}");
    shown
}

/// The pool file, the live manifest and the pinned snapshots.
fn setup(project: &Project) -> (String, String, Vec<String>) {
    let log = project.read(".ata/log.jsonl");
    let snapshots = log.lines().filter(|line| line.contains("snapshot_digest"));
    (
        project.read("ata/inputs.jsonl"),
        project.read("ata/ata-tool.json"),
        snapshots.map(str::to_owned).collect(),
    )
}

/// The proposal that waits after a recording that recorded nothing.
fn waiting(answer: &Value) -> &str {
    assert_eq!(answer["recording"]["recorded"], Value::Array(Vec::new()));
    let pending = answer["recording"]["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "{answer}");
    pending[0]["proposal"].as_str().unwrap()
}

fn unit_status(answer: &Value) -> &str {
    answer["units"][0]["status"].as_str().unwrap()
}

#[test]
fn given_inputs_wait_for_the_user_and_then_the_migration_goes_on() {
    let project = Project::new();
    project.start(&[], 0);
    assert_eq!(project.ata(&["--final"], 0)["end_state"], "done");
    let before = setup(&project);
    lose_trust(&project);
    let shown = recover(&project);
    assert!(shown.contains(&format!("Next: {NEXT}")), "{shown}");

    // Nothing to record by itself: the answer names the same command.
    let nothing = project.ata(&["start"], 2);
    assert_eq!(nothing["next"], NEXT, "{nothing}");
    let failed = project.ata(&["--final"], 1);
    assert_eq!(failed["end_state"], "fix", "{failed}");
    assert_eq!(failed["units"][0]["next"], NEXT, "{failed}");
    let shown = project.command(&[]).output().unwrap();
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(!shown.contains("ata recover"), "{shown}");

    let answer = project.ata(&["start", "--inputs", "inputs.jsonl"], 2);
    let proposal = waiting(&answer).to_owned();
    assert_eq!(unit_status(&answer), "discovered");
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains(&format!("proposal {proposal}")), "{next}");
    assert!(next.contains("ata decide"), "{next}");
    assert_eq!(setup(&project), before);

    // The person sees that the pinned copy is not from the trusted history.
    let warnings = answer["warnings"].to_string();
    assert!(warnings.contains("from before the recovery"), "{warnings}");

    // Undecided, it counts nowhere, and asking again opens no second proposal.
    let again = project.ata(&["start", "--inputs", "inputs.jsonl"], 2);
    assert_eq!(waiting(&again), proposal);
    let nothing = project.ata(&["diff"], 2);
    let message = nothing["message"].as_str().unwrap();
    assert!(
        message.contains(&proposal) && message.contains("ata decide"),
        "{message}"
    );
    project.ata(&["add", "inputs.jsonl"], 2);
    let last = project.ata(&["--final"], 1);
    assert_eq!(last["end_state"], "waiting-for-decision", "{last}");
    assert_eq!(last["units"][0]["next"], "ata decide", "{last}");

    let decide = project.command(&["decide", &proposal, "--approve"]);
    let output = ata_testkit::run_in_terminal(&decide, &format!("{proposal}\n"));
    let shown = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{shown}");
    assert!(shown.contains("knows them"), "{shown}");
    let published = project.ata(&["start"], 0);
    assert_eq!(unit_status(&published), "recorded", "{published}");
    assert_eq!(
        published["recording"]["recorded"][0]["proposal"],
        proposal.as_str()
    );
    assert_eq!(setup(&project), before);

    let compared = project.ata(&["diff"], 0);
    assert_eq!(compared["given"], 3, "{compared}");
    assert_eq!(compared["different"], 0, "{compared}");
    // Only the vary mark, which was kept while the recording waited, makes ATA try more.
    assert_ne!(compared["made"], 0, "{compared}");
    assert_eq!(project.ata(&["--final"], 0)["end_state"], "done");
    project.write("port/new.py", &RIGHT.replace("* value", "+ value"));
    project.ata(&["diff"], 1);
    assert_eq!(project.ata(&["--final"], 1)["end_state"], "fix");
}

#[test]
fn sample_files_wait_for_the_user_too() {
    let project = Project::new();
    project.write("src/old.py", "print(input()[::-1])\n");
    project.write("port/new.py", "text = input()\nprint(text[::-1])\n");
    project.write("samples/a.txt", "abc\n");
    project.write("samples/b.txt", "xyz\n");
    let start = [
        "start",
        "--old",
        "python3 src/old.py",
        "--new",
        "python3 port/new.py",
        "--samples",
        "samples",
    ];
    project.ata(&start, 0);
    lose_trust(&project);
    recover(&project);
    // The first command with everything in it works as well.
    let answer = project.ata(&start, 2);
    let proposal = waiting(&answer).to_owned();
    assert_eq!(
        waiting(&project.ata(&["start", "--samples", "samples"], 2)),
        proposal
    );
    project.decide(&proposal, true);
    // The same command goes on after the approval.
    let published = project.ata(&["start", "--samples", "samples"], 0);
    assert_eq!(unit_status(&published), "recorded", "{published}");
    project.ata(&["diff"], 0);
}

#[test]
fn a_mode_from_before_the_recovery_does_not_take_the_recording() {
    let project = Project::new();
    project.start(&[], 0);
    project.set_mode(DecisionMode::Skip);
    lose_trust(&project);
    recover(&project);
    waiting(&project.ata(&["start", "--inputs", "inputs.jsonl"], 2));

    project.set_mode(DecisionMode::Skip);
    let published = project.ata(&["start"], 0);
    assert_eq!(unit_status(&published), "recorded", "{published}");
    assert!(published["recording"]["recorded"][0]["proposal"].is_string());
}

#[test]
fn naming_the_commands_again_pins_the_copy_in_the_new_history() {
    let project = Project::new();
    project.start(&[], 0);
    lose_trust(&project);
    recover(&project);
    let commands = [
        "start",
        "--old",
        "python3 src/old.py",
        "--new",
        "python3 port/new.py",
        "--shared",
        "data",
        "--again",
    ];
    let answer = project.ata(&commands, 2);
    assert_eq!(answer["setup_changed"], true, "{answer}");
    assert_eq!(answer["warnings"], Value::Array(Vec::new()), "{answer}");
    assert_eq!(answer["next"], NEXT);
    let again = project.ata(&commands, 2);
    assert_eq!(again["setup_changed"], false, "{again}");
}
