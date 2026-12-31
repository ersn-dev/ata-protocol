//! What only a person may do: `ata snapshot`, `ata --show-hidden`, `ata decide` and `ata recover`
//! refuse to run without a terminal.

#[cfg(unix)]
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use super::start::Project;
#[cfg(unix)]
use super::{session_diff::body, start::RIGHT};
#[cfg(unix)]
use ata_types::{
    json::{canonical_json, parse_strict},
    scenario::Scenario,
};

#[test]
fn commands_for_a_person_refuse_without_a_terminal() {
    let project = Project::new();
    project.start(&[], 0);
    let log = project.read(".ata/log.jsonl");
    for (args, name) in [
        (&["snapshot"][..], "snapshot"),
        (&["decide"], "decide"),
        (&["recover"], "recover"),
    ] {
        let error = project.ata(args, 2);
        assert_eq!(error["code"], "invalid_request", "{error}");
        let message = error["message"].as_str().unwrap();
        let start = format!("{name} requires interactive stdin and stderr terminals");
        assert!(message.starts_with(&start), "{message}");
    }
    let output = project.command(&["--show-hidden"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("stdin, stdout and stderr"), "{message}");
    assert_eq!(project.read(".ata/log.jsonl"), log);
}

#[cfg(unix)]
#[test]
fn a_person_replaces_the_snapshot_in_a_terminal() {
    let project = Project::new();
    project.start(&[], 0);
    let output = ata_testkit::run_in_terminal(&project.command(&["snapshot"]), "");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{shown}");
    assert!(shown.starts_with("Replaced tool snapshot: "), "{shown}");
    assert!(shown.contains("replacement #1"), "{shown}");

    let hidden = project.command(&["--show-hidden", "--json"]);
    let refused = ata_testkit::run_in_terminal(&hidden, "");
    let shown = String::from_utf8(refused.stdout).unwrap();
    assert_eq!(refused.status.code(), Some(2), "{shown}");
    assert!(shown.contains("no --json"), "{shown}");
}

/// A migration with a pool of three inputs, whose policy hides one of them.
#[cfg(unix)]
fn hiding() -> Project {
    // The manifest ATA writes, with a pool from which inputs can be hidden.
    let model = Project::new();
    model.start(&[], 0);
    let project = Project::new();
    project.write(
        "ata/ata-manifest.json",
        &model.read("ata/ata-manifest.json"),
    );
    let pool = ["2", "7", "9"].map(|argument| {
        let scenario = Scenario::from_body(parse_strict(body(argument, "").trim()).unwrap());
        canonical_json(&scenario.unwrap().to_json()).unwrap() + "\n"
    });
    project.write("ata/inputs.jsonl", &pool.concat());
    let manifest = ["--manifest", "ata/ata-manifest.json", "--workspace", "port"];
    project.ata(&[&["start"], &manifest[..]].concat(), 0);
    project.write(
        "policy.json",
        r#"{"schema":"urn:ata-protocol:schema:policy:1","unit":"main","revision":1,"hidden_count":1}"#,
    );
    let policy = [
        "propose",
        "main",
        "--policy",
        "policy.json",
        "--reason",
        "hide one",
    ];
    let answer = project.ata(&policy, 0);
    project.decide(answer["proposal"]["id"].as_str().unwrap(), true);
    project
}

/// `ata --show-hidden` as a person runs it: the exit code and what the terminal shows.
#[cfg(unix)]
fn show_hidden(project: &Project) -> (Option<i32>, String) {
    let output = ata_testkit::run_in_terminal(&project.command(&["--show-hidden"]), "");
    let shown = String::from_utf8(output.stdout).unwrap();
    (output.status.code(), shown)
}

/// Every file of the project and of the authority folder, with its bytes.
#[cfg(unix)]
fn state(project: &Project) -> BTreeMap<PathBuf, Vec<u8>> {
    fn collect(folder: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, found);
            } else {
                let bytes = fs::read(&path).unwrap();
                found.insert(path, bytes);
            }
        }
    }
    let mut found = BTreeMap::new();
    collect(&project.path(".ata"), &mut found);
    collect(project.config.path(), &mut found);
    found
}

#[cfg(unix)]
#[test]
fn a_person_sees_the_hidden_inputs_of_the_last_check() {
    let project = hiding();
    let (code, shown) = show_hidden(&project);
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("No final check has run yet"), "{shown}");
    assert!(shown.contains("ata --final main"), "{shown}");

    project.write("port/new.py", &RIGHT.replace("* value", "* value + 1"));
    project.ata(&["--final"], 1);
    let before = state(&project);
    let (code, shown) = show_hidden(&project);
    assert_eq!(code, Some(0), "{shown}");
    assert_eq!(state(&project), before);
    // One input is hidden, and no secret input that no check has used is listed with it.
    assert!(shown.contains("1 hidden input"), "{shown}");
    assert_eq!(shown.matches("sha256:").count(), 1, "{shown}");
    assert!(shown.contains("input: {\"args\":"), "{shown}");
    assert!(shown.contains("Do not paste"), "{shown}");
    assert!(!shown.contains("Out of date"), "{shown}");

    project.write("port/new.py", RIGHT);
    let (code, shown) = show_hidden(&project);
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.contains("Out of date: target revision changed"),
        "{shown}"
    );
    assert!(shown.contains("1 hidden input"), "{shown}");

    let authority = state(&project);
    let bundle = |path: &&PathBuf| {
        let name = path.file_name().unwrap().to_str().unwrap();
        name.starts_with("gate-")
    };
    for path in authority.keys().filter(bundle) {
        fs::remove_file(path).unwrap();
    }
    let (code, shown) = show_hidden(&project);
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("not on this machine"), "{shown}");
}

#[cfg(unix)]
#[test]
fn a_check_that_hid_nothing_says_so() {
    let project = Project::new();
    project.start(&[], 0);
    project.ata(&["--final"], 0);
    let (code, shown) = show_hidden(&project);
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("hid no input"), "{shown}");
}

#[cfg(unix)]
#[test]
fn hidden_inputs_need_a_terminal_on_all_three_streams() {
    let project = hiding();
    project.ata(&["--final"], 0);
    let (_, shown) = show_hidden(&project);
    assert!(shown.contains("input: "), "{shown}");
    let with_shell = |line: &str| {
        let mut command = Command::new("sh");
        let ata = project.command(&[]);
        command.args(["-c", line]).arg(ata.get_program());
        command.current_dir(project.folder.path());
        for (name, value) in ata.get_envs() {
            command.env(name, value.unwrap());
        }
        ata_testkit::run_in_terminal(&command, "")
    };
    for line in [
        r#"exec "$0" --show-hidden </dev/null"#,
        r#"exec "$0" --show-hidden >/dev/null"#,
        r#"exec "$0" --show-hidden 2>/dev/null"#,
        r#"exec "$0" --show-hidden --json"#,
        r#""$0" --show-hidden | cat"#,
    ] {
        let output = with_shell(line);
        let shown = String::from_utf8(output.stdout).unwrap();
        assert!(!shown.contains("input: "), "{line}: {shown}");
        assert!(!shown.contains("sha256:"), "{line}: {shown}");
        if !line.ends_with("cat") {
            assert_eq!(output.status.code(), Some(2), "{line}: {shown}");
        }
    }
}
