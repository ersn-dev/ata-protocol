//! `ata` alone: the state of the migration, stale checks, and the note of the manifest.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use ata_runtime::Runtime;
use ata_types::{
    decisions::DecisionMode,
    json::{
        parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
};

use crate::{
    session_diff::Hiding,
    start::{Project, RIGHT, START},
};

const WRONG: &str = "import sys\nprint(\"wrong\", sys.argv[1:])\n";

fn started() -> Project {
    let project = Project::new();
    project.start(&[], 0);
    project
}

/// Run `ata` with `args`, whatever it exits with.
fn run(project: &Project, args: &[&str]) -> Output {
    project.command(args).output().unwrap()
}

/// `ata` alone for a person.
fn text(project: &Project) -> String {
    let output = run(project, &[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// `ata --json` alone.
fn status(project: &Project) -> Value {
    project.ata(&[], 0)
}

/// Every file of the project and of the local authority, without the tool-use log.
fn files(project: &Project) -> BTreeMap<PathBuf, Vec<u8>> {
    fn collect(folder: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, found);
            } else if !path.ends_with(".ata/work/tools.jsonl") {
                found.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    let mut found = BTreeMap::new();
    collect(project.folder.path(), &mut found);
    collect(project.config.path(), &mut found);
    found
}

#[test]
fn without_a_session_it_names_ata_start_and_exits_0() {
    let project = Project::new();
    let before = files(&project);
    let answer = status(&project);
    assert_eq!(answer, json!({"session": false, "next": "ata start"}));
    let shown = text(&project);
    assert!(shown.contains("Nothing is set up"), "{shown}");
    assert!(shown.contains("Next: ata start --old"), "{shown}");
    assert_eq!(files(&project), before);
    assert!(!project.path(".ata").exists());
}

#[test]
fn done_is_only_said_of_a_check_that_still_holds() {
    let project = started();
    let answer = status(&project);
    assert_eq!(answer["state"], "not-checked", "{answer}");
    let unit = &answer["units"][0];
    assert_eq!(unit["inputs"], 3, "{answer}");
    assert_eq!(unit["last_check"], Value::Null, "{answer}");
    assert!(
        answer["next"].as_str().unwrap().contains("ata --final"),
        "{answer}"
    );
    let shown = text(&project);
    let mut lines = shown.lines();
    assert_eq!(lines.next(), Some("State: not-checked"), "{shown}");
    assert!(
        lines.next().unwrap().starts_with("Next: ata diff"),
        "{shown}"
    );

    project.ata(
        &["add", "printf '{\"args\":[\"7\"]}'", "--as", "generator"],
        0,
    );
    project.ata(&["--final"], 0);
    let before = files(&project);
    // It reads stored results and files only: no program can be found on this path.
    let output = project
        .command(&["--json"])
        .env("PATH", "/nonexistent")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let answer = status(&project);
    let without_path = String::from_utf8(output.stdout).unwrap();
    assert_eq!(parse_strict(&without_path).unwrap(), answer);
    assert_eq!(answer["state"], "done", "{answer}");
    assert_eq!(answer.get("next"), None, "{answer}");
    let unit = &answer["units"][0];
    assert_eq!(unit["last_check"]["passed"], true, "{answer}");
    assert_eq!(unit["last_check"]["stale_reasons"], json!([]), "{answer}");
    assert_eq!(unit["generators"].as_array().unwrap().len(), 1, "{answer}");
    let independence = unit["last_check"]["independence"].as_str().unwrap();
    let shown = text(&project);
    assert!(shown.starts_with("State: done\n"), "{shown}");
    assert!(shown.contains(independence), "{shown}");
    assert!(shown.contains("printf"), "{shown}");
    assert_eq!(files(&project), before);

    project.write("port/new.py", &format!("{RIGHT}\n# changed\n"));
    let answer = status(&project);
    assert_eq!(answer["state"], "not-checked", "{answer}");
    let unit = &answer["units"][0];
    assert_eq!(unit["last_check"]["passed"], true, "{answer}");
    assert_ne!(unit["last_check"]["stale_reasons"], json!([]), "{answer}");
    assert!(
        answer["next"].as_str().unwrap().contains("ata --final"),
        "{answer}"
    );
    let shown = text(&project);
    assert!(!shown.contains("State: done"), "{shown}");
    assert!(shown.contains("Broken or out of date"), "{shown}");

    project.write("port/new.py", WRONG);
    run(&project, &["--final"]);
    let answer = status(&project);
    assert_eq!(answer["state"], "fix", "{answer}");
    assert!(
        answer["next"].as_str().unwrap().contains("fix the target"),
        "{answer}"
    );
    assert_ne!(answer["units"][0]["problems"], json!([]), "{answer}");
}

#[test]
fn a_changed_original_is_named_before_and_after_a_check() {
    let project = started();
    project.write("src/helper.py", "def rate():\n    return 4\n");
    let answer = status(&project);
    assert_eq!(answer["state"], "not-checked", "{answer}");
    let problems = answer["units"][0]["problems"].to_string();
    assert!(problems.contains("the original changed"), "{answer}");
    assert!(
        answer["next"]
            .as_str()
            .unwrap()
            .contains("ata start --again"),
        "{answer}"
    );
}

#[test]
fn a_changed_original_after_a_check_without_it_is_not_done() {
    let project = started();
    project.ata(&["reproduce"], 0);
    let away = project.config.path().join("original");
    fs::rename(project.path("src"), &away).unwrap();
    project.ata(&["--final", "main", "--env", "separate"], 0);
    fs::rename(&away, project.path("src")).unwrap();
    assert_eq!(status(&project)["state"], "done");

    project.write("src/helper.py", "def rate():\n    return 4\n");
    let answer = status(&project);
    assert_eq!(answer["state"], "not-checked", "{answer}");
    let problems = answer["units"][0]["problems"].to_string();
    assert!(problems.contains("the original changed"), "{answer}");
    assert!(
        answer["next"]
            .as_str()
            .unwrap()
            .contains("ata start --again"),
        "{answer}"
    );
}

#[test]
fn a_unit_with_only_new_requirements_is_not_told_to_record() {
    let model = started();
    let project = Project::new();
    project.write(
        "ata/ata-manifest.json",
        &model.read("ata/ata-manifest.json"),
    );
    project.write("ata/inputs.jsonl", "");
    let start = [
        "start",
        "--manifest",
        "ata/ata-manifest.json",
        "--workspace",
        "port",
    ];
    run(&project, &start);
    assert!(
        status(&project)["next"]
            .as_str()
            .unwrap()
            .starts_with("ata start")
    );

    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "run", "input": {"$map": [["args", ["9"]]]}}],
        "points": {"end": {"after_step": 0, "components": ["stdout"]}},
    }))
    .unwrap();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "main",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {"new": {
            "category": "new-requirement",
            "selector": {"scenario": scenario.scenario_id, "path": "end:$"},
            "expected": {"stdout": "nine"},
        }},
        "new_requirement_scenarios": [scenario.to_json()],
    });
    project.write("contract.json", &contract.to_string());
    project.ata(
        &[
            "propose",
            "main",
            "--contract",
            "contract.json",
            "--reason",
            "new",
        ],
        0,
    );
    project.decide("p-1", true);
    let answer = status(&project);
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains("ata --final main"), "{answer}");
}

#[test]
fn a_last_diff_that_could_not_check_is_not_shown_as_all_the_same() {
    let project = started();
    let made = project.path("made.txt");
    project.write(
        "port/new.py",
        &format!("open({made:?}, \"w\").write(\"x\")\n{RIGHT}"),
    );
    run(&project, &["diff"]);
    let answer = status(&project);
    let diff = &answer["units"][0]["last_diff"];
    assert_eq!(diff["different"], 0, "{answer}");
    assert_eq!(diff["verdict"], "not-checked", "{answer}");
    let shown = text(&project);
    assert!(shown.contains("result not checked"), "{shown}");
}

#[test]
fn a_waiting_proposal_and_what_a_mode_accepted_are_named() {
    let project = started();
    project.write(
        "port/new.py",
        &RIGHT.replace("\"negative amount\", file", "\"below zero\", file"),
    );
    let propose = ["propose", "main", "--ignore-stderr", "--reason", "wording"];
    run(&project, &propose);
    run(&project, &["--final"]);
    let answer = status(&project);
    assert_eq!(answer["state"], "waiting-for-decision", "{answer}");
    assert!(
        answer["next"].as_str().unwrap().contains("ata decide"),
        "{answer}"
    );
    let shown = text(&project);
    assert!(shown.contains("Waiting for a decision"), "{shown}");
    assert!(shown.contains("wording"), "{shown}");

    project.set_mode(DecisionMode::Auto);
    let answer = status(&project);
    let decisions = &answer["units"][0]["decisions"];
    assert_eq!(decisions["accepted"][0]["accepted_by"], "auto", "{answer}");
    assert_eq!(answer["state"], "not-checked", "{answer}");
    let shown = text(&project);
    assert!(shown.contains("Accepted without the user"), "{shown}");

    project.ata(&["--final"], 0);
    let shown = text(&project);
    let line = shown
        .lines()
        .find(|line| line.contains("Last final check"))
        .unwrap();
    assert!(
        line.contains("accepted by the agent's decision (mode auto)"),
        "{shown}"
    );
}

#[test]
fn with_a_build_step_nothing_is_built_and_a_passed_check_is_not_called_done() {
    let project = Project::new();
    let built = project.config.path().join("built.log");
    project.write(
        "port/build.py",
        &format!(
            "import os, shutil\nopen({built:?}, 'a').write('x')\nos.makedirs('out', exist_ok=True)\nshutil.copy('new.py', 'out/new.py')\n"
        ),
    );
    let mut start = START.to_vec();
    start[4] = "python3 port/out/new.py";
    start.extend(["--build", "python3 build.py"]);
    project.ata(&start, 0);
    project.ata(&["--final"], 0);
    let log = fs::read_to_string(&built).unwrap();
    let before = files(&project);
    let answer = status(&project);
    assert_eq!(fs::read_to_string(&built).unwrap(), log);
    assert_eq!(files(&project), before);
    assert_eq!(answer["state"], "not-checked", "{answer}");
    let check = &answer["units"][0]["last_check"];
    assert_eq!(check["passed"], true, "{answer}");
    assert_eq!(check["target_unknown"], true, "{answer}");
    assert_eq!(check["stale_reasons"], json!([]), "{answer}");
    assert!(
        answer["next"].as_str().unwrap().contains("ata --final"),
        "{answer}"
    );
    let shown = text(&project);
    assert!(shown.contains("only ata --final can tell"), "{shown}");
    assert!(!shown.contains("changed since"), "{shown}");
}

#[test]
fn hidden_inputs_appear_as_counts_only() {
    let hiding = Hiding::new();
    let project = &hiding.project;
    let answer = status(project);
    assert_eq!(answer["units"][0]["inputs"], Value::Null, "{answer}");
    assert!(text(project).contains("withheld"));

    project.ata(&["--final"], 0);
    project.write("port/new.py", WRONG);
    run(project, &["diff"]);
    let answer = status(project);
    let unit = &answer["units"][0];
    assert!(unit["inputs"].is_u64(), "{answer}");
    let diff = &unit["last_diff"];
    assert!(diff["different"].as_u64() > Some(0), "{answer}");
    assert_eq!(diff["protected"], false, "{answer}");
    assert_eq!(diff.get("first"), None, "{answer}");
    let shown = text(project);
    assert!(shown.contains("working result"), "{shown}");
    for said in [shown, answer.to_string()] {
        assert!(!said.contains("secret-"), "{said}");
        assert!(!said.contains("first difference"), "{said}");
    }
}

#[test]
fn the_last_diff_is_a_working_result_and_a_damaged_one_is_left_out() {
    let project = started();
    project.write("port/new.py", WRONG);
    run(&project, &["diff"]);
    let answer = status(&project);
    let diff = &answer["units"][0]["last_diff"];
    assert!(diff["different"].as_u64() > Some(0), "{answer}");
    assert!(diff["first"]["input"]["args"].is_array(), "{answer}");
    let shown = text(&project);
    assert!(shown.contains("working result, not evidence"), "{shown}");
    assert!(shown.contains("first difference"), "{shown}");

    project.write(".ata/work/last-diff.json", "{");
    let answer = status(&project);
    assert_eq!(answer["units"][0].get("last_diff"), None, "{answer}");
    assert!(!text(&project).contains("Last ata diff"));
}

#[test]
fn the_note_of_the_manifest_is_shown_bound_and_kept() {
    let project = started();
    let manifest = "ata/ata-manifest.json";
    let mut noted = parse_strict(&project.read(manifest)).unwrap();
    let replace = |noted: &Value| {
        project.write(manifest, &noted.to_string());
        Runtime::replace_snapshot(project.folder.path().into(), project.config())
    };

    noted["note"] = json!("x".repeat(1001));
    let refused = replace(&noted).unwrap_err();
    assert!(refused.message.contains("1000"), "{refused:?}");

    noted["note"] = json!("Keep the exit codes.\nThe rate is in data/.");
    replace(&noted).unwrap();
    let answer = status(&project);
    assert_eq!(answer["manifest_note"], noted["note"], "{answer}");
    let shown = text(&project);
    assert!(shown.contains("Note from the manifest"), "{shown}");
    assert!(shown.contains("Keep the exit codes."), "{shown}");
    assert!(shown.contains("The rate is in data/."), "{shown}");

    project.ata(&["diff"], 0);
    project.ata(&["start", "--again"], 0);
    let mut changed = START.to_vec();
    changed.truncate(7);
    changed.insert(1, "--again");
    changed.extend(["--timeout-seconds", "20"]);
    // The new time limit changes the original side, so the new recording waits.
    project.ata(&changed, 2);
    let answer = status(&project);
    assert_eq!(answer["manifest_note"], noted["note"], "{answer}");
    assert!(project.read(manifest).contains("Keep the exit codes."));
}

#[test]
fn the_checkers_of_the_target_are_listed_as_a_policy_names_them() {
    let project = started();
    assert_eq!(status(&project)["checkers"], json!([]));
    assert!(!text(&project).contains("Checkers"));

    let manifest = "ata/ata-manifest.json";
    let mut checked = parse_strict(&project.read(manifest)).unwrap();
    project.write("ata/lint.py", "raise SystemExit(0)\n");
    checked["targets"]["new"]["files"] = json!({"lint": "lint.py"});
    checked["targets"]["new"]["checkers"] = json!({"lint": {
        "version": "1.2.0",
        "kind": "x-lint",
        "command": ["python3", "lint.py"],
        "files": ["lint"],
    }});
    project.write(manifest, &checked.to_string());
    let mut runtime = Runtime::replace_snapshot(project.folder.path().into(), project.config())
        .map(|_| ata_runtime::open(project.folder.path().into(), project.config()).unwrap());
    let known = runtime.as_mut().unwrap().default_checkers().unwrap();
    assert_eq!(known.len(), 1);

    let answer = status(&project);
    assert_eq!(
        answer["checkers"],
        json!([{"name": "lint", "version": "1.2.0", "digest": known[0].identity.digest}]),
        "{answer}"
    );
    let line = format!("  lint  version 1.2.0  {}\n", known[0].identity.digest);
    let shown = text(&project);
    assert!(shown.contains(&line), "{shown}");
}
