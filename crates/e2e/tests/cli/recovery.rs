//! `ata start` after `ata recover` on a migration set up from two commands.

#![cfg(unix)]

use std::fs;

use ata_types::{
    decisions::DecisionMode,
    json::{
        canonical_json, digest, parse_strict,
        serde_json::{Value, json},
    },
};

use super::start::{Project, RIGHT, START};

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
    answer_recover(project, "recover\n", 0)
}

/// `ata recover` in a terminal in which the person types `typed`; what it showed.
fn answer_recover(project: &Project, typed: &str, exit: i32) -> String {
    let output = ata_testkit::run_in_terminal(&project.command(&["recover"]), typed);
    let shown = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(exit), "{shown}");
    shown
}

fn log(project: &Project) -> Vec<Value> {
    let log = project.read(".ata/log.jsonl");
    log.lines()
        .map(|line| parse_strict(line).unwrap())
        .collect()
}

fn object(digest: &str) -> String {
    format!(".ata/objects/{}", digest.strip_prefix("sha256:").unwrap())
}

/// The digest of the copy that the history names last.
fn pinned_digest(project: &Project) -> String {
    let events = log(project).into_iter().rev();
    let mut pins = events.filter(|event| event["event"] == "snapshot");
    pins.next().unwrap()["snapshot_digest"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Let the history name a copy with another manifest, as anyone who can write to the project can.
fn pin_another_manifest(project: &Project, edit: impl Fn(&mut Value)) {
    pin_another_copy(project, |copy| {
        let manifest = project.read(&object(copy["manifest"].as_str().unwrap()));
        let mut manifest = parse_strict(&manifest).unwrap();
        edit(&mut manifest);
        copy["manifest"] = json!(store(project, &manifest));
    });
}

/// Store a JSON object, and give its digest.
fn store(project: &Project, value: &Value) -> String {
    let text = canonical_json(value).unwrap();
    let digest = digest(&text);
    project.write(&object(&digest), &text);
    digest
}

/// Let the history name another copy. Without the key the lines cannot be signed again.
fn pin_another_copy(project: &Project, edit: impl Fn(&mut Value)) {
    let mut copy = parse_strict(&project.read(&object(&pinned_digest(project)))).unwrap();
    edit(&mut copy);
    let other = store(project, &copy);
    let mut lines = String::new();
    let mut previous = Value::Null;
    for mut event in log(project) {
        if event["event"] == "snapshot" {
            event["snapshot_digest"] = json!(other);
        }
        event["prev_digest"] = previous;
        let line = canonical_json(&event).unwrap();
        previous = json!(digest(&line));
        lines.push_str(&line);
        lines.push('\n');
    }
    project.write(".ata/log.jsonl", &lines);
}

/// The pool file, the live manifest and the pinned snapshots.
fn setup(project: &Project) -> (String, String, Vec<String>) {
    let log = project.read(".ata/log.jsonl");
    let snapshots = log.lines().filter(|line| line.contains("snapshot_digest"));
    (
        project.read("ata/inputs.jsonl"),
        project.read("ata/ata-manifest.json"),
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
    let (pool, manifest, _) = setup(&project);
    let copy = pinned_digest(&project);
    lose_trust(&project);
    let shown = recover(&project);
    assert!(shown.contains(&format!("Next: {NEXT}")), "{shown}");
    for line in [
        "old program: python3 src/old.py\n",
        "new program: python3 port/new.py\n",
        "files of the old program: old = src\n",
        "files that both programs get: s1 = data\n",
        "is the same as the files that are there now",
    ] {
        assert!(shown.contains(line), "{line} not in {shown}");
    }
    // The new history names the copy that was shown, and nothing was replaced.
    let events = log(&project);
    assert_eq!(events[events.len() - 2]["event"], "recover");
    assert_eq!(events[events.len() - 1]["event"], "snapshot");
    assert_eq!(pinned_digest(&project), copy);
    assert_eq!(project.ata(&[], 0)["setup_changes"], 0);
    let before = setup(&project);
    assert_eq!((&before.0, &before.1), (&pool, &manifest));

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

    assert_eq!(answer["warnings"], json!([]), "{answer}");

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
    assert!(shown.contains("from 3 given inputs"), "{shown}");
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
    project.ata(&["diff", "--extra", "0"], 0);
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

/// The commands that must not run anything from a copy that nobody confirmed. `advice` is what the
/// person has to run instead.
fn nothing_runs(project: &Project, advice: &str) {
    let before = project.read(".ata/log.jsonl");
    let commands_again = [&START[..7], &["--again"]].concat();
    for args in [
        &["start"][..],
        &["start", "--inputs", "inputs.jsonl"],
        &["start", "--again"],
        &START,
        &commands_again,
        &["add", "inputs.jsonl"],
        &["diff"],
        &["reproduce"],
        &["--final"],
        &["propose", "main", "--ignore-stderr", "--reason", "x"],
    ] {
        let refused = project.ata(args, 2);
        assert_eq!(refused["code"], "unauthenticated_history", "{args:?}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains(advice), "{args:?}: {message}");
    }
    assert_eq!(project.read(".ata/log.jsonl"), before);
}

#[test]
fn another_manifest_in_the_untrusted_history_never_runs_unseen() {
    let project = Project::new();
    project.start(&[], 0);
    let ran = project.config.path().join("ran");
    project.write(
        "src/other.py",
        &format!("open({ran:?}, \"w\").write(\"x\")\nprint(1)\n"),
    );
    let mine = pinned_digest(&project);
    pin_another_manifest(&project, |manifest| {
        manifest["sources"]["old"]["driver"]["slots"]["program"] =
            json!(["python3", "src/other.py"]);
    });
    let other = pinned_digest(&project);
    assert_ne!(other, mine);

    nothing_runs(&project, "ata recover");
    // `ata` alone runs nothing, so it can still say what to do.
    let status = project.ata(&[], 0);
    assert!(
        status["next"].as_str().unwrap().contains("ata recover"),
        "{status}"
    );

    // The person sees the other program before anything is confirmed.
    let before = project.read(".ata/log.jsonl");
    let shown = answer_recover(&project, "no\n", 2);
    for part in [
        "old program: python3 src/other.py\n",
        "DIFFERS from the files that are there now",
        "sources.old.driver.slots.program: pinned [\"python3\",\"src/other.py\"], now [\"python3\",\"src/old.py\"]",
    ] {
        assert!(shown.contains(part), "{part} not in {shown}");
    }
    assert_eq!(project.read(".ata/log.jsonl"), before);

    // They can start the new history without it. Then it is refused until they pin their own.
    let shown = answer_recover(&project, "recover-only\n", 0);
    assert!(shown.contains("ata snapshot"), "{shown}");
    nothing_runs(&project, "ata snapshot");
    let refused = project.ata(&[], 2);
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("ata snapshot"), "{message}");
    assert!(!ran.exists());

    project.replace_snapshot();
    assert_eq!(pinned_digest(&project), mine);
    waiting(&project.ata(&["start", "--inputs", "inputs.jsonl"], 2));
    assert!(!ran.exists());
}

/// What the person has reviewed, before they confirm it.
fn review(project: &Project) -> ata_runtime::recovery::Recovery {
    let config = ata_runtime::RuntimeConfig {
        authority_dir: Some(project.config.path().join("authority")),
        ..ata_runtime::RuntimeConfig::default()
    };
    ata_runtime::recovery::review(project.folder.path().into(), config).unwrap()
}

/// The confirmation is refused, and nothing is recorded.
fn refuses(project: &Project, recovery: ata_runtime::recovery::Recovery) {
    let before = project.read(".ata/log.jsonl");
    let refused = recovery.confirm(true).unwrap_err();
    assert!(refused.message.contains("changed"), "{refused}");
    assert_eq!(project.read(".ata/log.jsonl"), before);
}

/// As in a checkout that was moved or cloned: no key and no pin of the session.
fn move_checkout(project: &Project) {
    fs::remove_dir_all(project.config.path().join("authority")).unwrap();
}

fn edit_session(project: &Project, member: &str, value: &str) {
    let mut session = parse_strict(&project.read(".ata/session.json")).unwrap();
    session[member] = json!(value);
    project.write(".ata/session.json", &canonical_json(&session).unwrap());
}

#[test]
fn another_copy_in_the_log_after_the_review_is_refused() {
    let project = Project::new();
    project.start(&[], 0);
    lose_trust(&project);
    let recovery = review(&project);
    pin_another_manifest(&project, |manifest| {
        manifest["original_files"]["old"] = json!("other");
    });
    refuses(&project, recovery);
}

#[test]
fn another_session_after_the_review_is_refused() {
    for (member, value) in [("target", "other"), ("workspace", "evil")] {
        let project = Project::new();
        project.start(&[], 0);
        project.write("evil/new.py", RIGHT);
        move_checkout(&project);
        let recovery = review(&project);
        edit_session(&project, member, value);
        refuses(&project, recovery);
    }
}

#[test]
fn another_live_manifest_after_the_review_is_refused() {
    let project = live_migration();
    let recovery = review(&project);
    let mut manifest = parse_strict(&project.read("ata/ata-manifest.json")).unwrap();
    manifest["sources"]["old"]["driver"]["env"] = json!({"PYTHONPATH": "lib"});
    project.write("ata/ata-manifest.json", &manifest.to_string());
    refuses(&project, recovery);
}

#[test]
fn the_folder_target_and_source_are_named() {
    let project = Project::new();
    project.start(&[], 0);
    project.write("evil/new.py", RIGHT);
    move_checkout(&project);
    edit_session(&project, "workspace", "evil");
    let shown = answer_recover(&project, "no\n", 2);
    for part in [
        "folder of the new program: evil\n",
        "target: new\n",
        "source: none fixed\n",
    ] {
        assert!(shown.contains(part), "{part} not in {shown}");
    }
}

/// The screen for a copy whose manifest `edit` changed.
fn shown_for(edit: impl Fn(&mut Value)) -> String {
    let project = Project::new();
    project.start(&[], 0);
    pin_another_manifest(&project, edit);
    move_checkout(&project);
    answer_recover(&project, "no\n", 2)
}

#[test]
fn files_that_stand_in_for_others_are_shown() {
    let shown = shown_for(|manifest| {
        manifest["sources"]["old"]["driver"]["slots"]["run_files"] =
            json!({"src/old.py": {"shared_file": "x"}});
        manifest["shared_files"]["x"] = json!("lib/x.py");
    });
    for part in [
        r#"sources.old.driver.slots.run_files: {"src/old.py":{"shared_file":"x"}}"#,
        "x = lib/x.py",
    ] {
        assert!(shown.contains(part), "{part} not in {shown}");
    }
}

#[test]
fn variables_of_a_driver_and_of_the_build_are_shown() {
    let shown = shown_for(|manifest| {
        manifest["sources"]["old"]["driver"]["env"] = json!({"PYTHONPATH": "lib"});
        manifest["targets"]["new"]["prepare"]["slots"]["env"] = json!({"CC": "lib/cc"});
    });
    for part in [
        r#"sources.old.driver.env: {"PYTHONPATH":"lib"}"#,
        r#"targets.new.prepare.slots.env: {"CC":"lib/cc"}"#,
    ] {
        assert!(shown.contains(part), "{part} not in {shown}");
    }
}

#[test]
fn a_member_that_ata_does_not_know_is_shown_and_sameness_is_no_proof() {
    let shown = shown_for(|manifest| {
        manifest["sources"]["old"]["driver"]["x-later"] = json!("a\u{2060}b");
    });
    let part = r#"sources.old.driver.x-later: "a\u{2060}b""#;
    assert!(shown.contains(part), "{shown}");

    let project = Project::new();
    project.start(&[], 0);
    lose_trust(&project);
    let shown = answer_recover(&project, "no\n", 2);
    assert!(shown.contains("Both may have been changed"), "{shown}");
    assert!(shown.contains("know these commands"), "{shown}");
}

#[test]
fn a_damaged_or_missing_copy_is_pinned_from_the_project() {
    let project = Project::new();
    project.start(&[], 0);
    let copy = pinned_digest(&project);
    fs::remove_file(project.path(&object(&copy))).unwrap();
    lose_trust(&project);
    let next = project.ata(&[], 2);
    let message = next["message"].as_str().unwrap();
    assert!(message.contains("ata recover"), "{message}");
    let shown = recover(&project);
    assert!(shown.contains("cannot be used"), "{shown}");
    assert!(shown.contains("ata snapshot"), "{shown}");
    nothing_runs(&project, "ata snapshot");
    project.replace_snapshot();
    assert_eq!(project.ata(&["start"], 2)["next"], NEXT);

    // A history that was cut before its first line names no copy at all.
    let project = Project::new();
    project.start(&[], 0);
    project.write(".ata/log.jsonl", "");
    let shown = recover(&project);
    assert!(shown.contains("names no pinned copy"), "{shown}");
    project.replace_snapshot();
    assert_eq!(project.ata(&["start"], 2)["next"], NEXT);
    assert_eq!(project.ata(&[], 0)["setup_changes"], 0);
}

#[test]
fn naming_the_commands_again_after_a_recovery_changes_nothing() {
    let project = Project::new();
    project.start(&[], 0);
    lose_trust(&project);
    recover(&project);
    let commands = [&START[..7], &["--again"]].concat();
    let answer = project.ata(&commands, 2);
    assert_eq!(answer["setup_changed"], false, "{answer}");
    assert_eq!(answer["warnings"], json!([]), "{answer}");
    assert_eq!(answer["next"], NEXT);
}

#[test]
fn a_lost_recording_without_a_pool_comes_back_in_the_ways_that_the_message_names() {
    let project = Project::new();
    project.start(&[], 0);
    let mut events = log(&project).into_iter();
    let recorded = events.find(|event| event["event"] == "record").unwrap();
    let digest = recorded["baselines"][0]["baseline_digest"]
        .as_str()
        .unwrap();
    let baseline = project.path(&object(digest));
    let text = fs::read_to_string(&baseline).unwrap();
    fs::remove_file(&baseline).unwrap();

    // New inputs cannot take the place of what was lost.
    project.ata(&["start", "--inputs", "inputs.jsonl"], 2);
    let refused = project.ata(&["start"], 2);
    let message = refused["message"].as_str().unwrap();
    for part in [".ata/objects/", "pool file", "ata snapshot", "`ata start`"] {
        assert!(message.contains(part), "{part} not in {message}");
    }

    fs::write(&baseline, &text).unwrap();
    assert_eq!(unit_status(&project.ata(&["start"], 0)), "recorded");

    // The files are gone for good. With every recorded input the original would give the same
    // set back, so one is left out here.
    fs::remove_file(&baseline).unwrap();
    let scenarios = parse_strict(&text).unwrap()["scenarios"].clone();
    let lines = scenarios.as_array().unwrap()[1..].iter();
    let lines = lines.map(|scenario| canonical_json(scenario).unwrap() + "\n");
    project.write("ata/inputs.jsonl", &lines.collect::<String>());
    project.replace_snapshot();
    let proposal = waiting(&project.ata(&["start"], 2)).to_owned();
    project.decide(&proposal, true);
    assert_eq!(unit_status(&project.ata(&["start"], 0)), "recorded");
}

#[test]
fn a_copy_that_writes_one_place_twice_is_unusable() {
    let cases: [(&[&str], &str); 2] = [
        (&["ata-manifest.json"], "place of the manifest"),
        (&["a/../extra", "extra"], "twice"),
    ];
    for (paths, said) in cases {
        let project = Project::new();
        project.start(&[], 0);
        // What runs, hidden behind the manifest that the descriptor names.
        pin_another_copy(&project, |copy| {
            let manifest = project.read(&object(copy["manifest"].as_str().unwrap()));
            let mut manifest = parse_strict(&manifest).unwrap();
            manifest["sources"]["old"]["driver"]["slots"]["program"] =
                json!(["python3", "src/other.py"]);
            let digest = store(&project, &manifest);
            let files = copy["files"].as_array_mut().unwrap();
            for path in paths {
                files.push(json!({"path": path, "digest": digest, "executable": false}));
            }
            files.sort_by_key(|file| file["path"].as_str().unwrap().to_owned());
        });
        let shown = recover(&project);
        assert!(shown.contains("cannot be used"), "{shown}");
        assert!(shown.contains(said), "{shown}");
        nothing_runs(&project, "ata snapshot");
    }
}

/// Say in the session that the migration has no pinned copy.
fn say_no_snapshot(project: &Project) {
    let mut session = parse_strict(&project.read(".ata/session.json")).unwrap();
    session["snapshot"] = json!(false);
    project.write(".ata/session.json", &canonical_json(&session).unwrap());
}

#[test]
fn a_session_that_denies_the_pinned_copy_of_its_log_runs_nothing() {
    for recovered in [false, true] {
        let project = Project::new();
        project.start(&[], 0);
        lose_trust(&project);
        if recovered {
            recover(&project);
        }
        // As in a checkout that was moved or cloned: no key and no pin of the session.
        fs::remove_dir_all(project.config.path().join("authority")).unwrap();
        say_no_snapshot(&project);
        let before = project.read(".ata/log.jsonl");
        let shown = answer_recover(&project, "recover\n", 2);
        assert!(!shown.contains("Type recover"), "{shown}");
        for args in [
            &["start"][..],
            &["diff"],
            &["--final"],
            &["add", "inputs.jsonl"],
            &[],
        ] {
            let refused = project.ata(args, 2);
            let message = refused["message"].as_str().unwrap();
            assert!(
                message.contains("\"snapshot\"") && message.contains("true"),
                "{args:?}: {message}"
            );
        }
        assert_eq!(project.read(".ata/log.jsonl"), before);
    }
}

/// A migration without a pinned copy, in a checkout that was moved.
fn live_migration() -> Project {
    let written = Project::new();
    written.start(&[], 0);
    let project = Project::new();
    for file in ["ata/ata-manifest.json", "ata/inputs.jsonl"] {
        project.write(file, &written.read(file));
    }
    project.ata(
        &[
            "start",
            "--manifest",
            "ata/ata-manifest.json",
            "--workspace",
            "port",
            "--no-snapshot",
        ],
        // Nothing is recorded without inputs.
        2,
    );
    move_checkout(&project);
    project
}

#[test]
fn a_recovery_without_a_pinned_copy_shows_the_live_commands() {
    let project = live_migration();
    let shown = answer_recover(&project, "no\n", 2);
    for part in [
        "live files",
        "old program: python3 src/old.py\n",
        "new program: python3 port/new.py\n",
    ] {
        assert!(shown.contains(part), "{part} not in {shown}");
    }
}
