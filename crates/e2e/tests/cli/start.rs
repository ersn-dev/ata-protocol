//! `ata start` on small Python programs: a manifest written for two commands, a manifest that
//! exists, what stops it, and what a second start does.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use ata_runtime::RuntimeConfig;
use ata_testkit::{INC_PROGRAM, install_test_tool};
use ata_types::{
    api::{DecideRequest, ProposalRequest},
    json::{
        parse_strict,
        serde_json::{Value, json},
    },
};
use tempfile::TempDir;

/// Reads a module of its own and a shared file, writes a file, and refuses some arguments.
const OLD: &str = r#"import sys
from helper import rate
try:
    amount = int(sys.argv[1])
except (IndexError, ValueError):
    sys.exit("not a number")
if amount < 0:
    sys.exit("negative amount")
with open("out.txt", "w") as out:
    out.write(str(amount) + "\n")
print(amount * rate())
"#;

const HELPER: &str = "def rate():\n    return int(open(\"data/rate.txt\").read())\n";

pub(super) const RIGHT: &str = r#"import sys
try:
    value = int(sys.argv[1])
except (IndexError, ValueError):
    sys.exit("not a number")
if value < 0:
    print("negative amount", file=sys.stderr)
    sys.exit(1)
open("out.txt", "w").write(f"{value}\n")
print(int(open("data/rate.txt").read()) * value)
"#;

const INPUTS: &str = "{\"args\":[\"2\"]}\n{\"args\":[{\"vary\":\"5\"}]}\n{\"args\":[\"-1\"]}\n";
const LINE: &str = "This migration uses ATA. Run `ata` first.";

pub(super) struct Project {
    pub(super) folder: TempDir,
    pub(super) config: TempDir,
}

impl Project {
    pub(super) fn new() -> Self {
        let project = Self {
            folder: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
        };
        project.write("src/old.py", OLD);
        project.write("src/helper.py", HELPER);
        project.write("data/rate.txt", "3");
        project.write("port/new.py", RIGHT);
        project.write("inputs.jsonl", INPUTS);
        project
    }

    pub(super) fn path(&self, path: &str) -> PathBuf {
        self.folder.path().join(path)
    }

    pub(super) fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub(super) fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    pub(super) fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ata_testkit::ata_bin());
        command
            .args(args)
            .current_dir(self.folder.path())
            .env("ATA_AUTHORITY_DIR", self.config.path().join("authority"));
        command
    }

    /// Run `ata` and return its answer as JSON; the error when it has one.
    pub(super) fn ata(&self, args: &[&str], exit: i32) -> Value {
        json_of(self.command(args).arg("--json"), exit)
    }

    /// `ata start` for the two programs, with `more` options.
    pub(super) fn start(&self, more: &[&str], exit: i32) -> Value {
        self.ata(&[&START[..], more].concat(), exit)
    }

    /// `ata start` that has to stop with a message and to leave nothing behind.
    fn stops(&self, args: &[&str]) -> String {
        let before = self.everything();
        let error = self.ata(&[&["start"], args].concat(), 2);
        assert_eq!(self.everything(), before, "{args:?}: {error}");
        error["message"].as_str().unwrap().to_owned()
    }

    fn everything(&self) -> BTreeSet<PathBuf> {
        let mut found = BTreeSet::new();
        collect(self.folder.path(), &mut found);
        found
    }

    fn status(&self) -> String {
        let status = self.ata(&["status"], 0);
        status["units"][0]["status"].as_str().unwrap().to_owned()
    }

    pub(super) fn decide(&self, proposal: &str, approve: bool) {
        let config = RuntimeConfig {
            authority_dir: Some(self.config.path().join("authority")),
            ..RuntimeConfig::default()
        };
        let mut runtime = ata_runtime::open(self.folder.path().into(), config).unwrap();
        let reviewed = runtime
            .api()
            .proposal(ProposalRequest {
                proposal: proposal.to_owned(),
            })
            .unwrap();
        runtime
            .api()
            .decide(DecideRequest {
                proposal: proposal.to_owned(),
                proposal_digest: reviewed.proposal_digest,
                approve,
            })
            .unwrap();
    }
}

pub(super) const START: [&str; 9] = [
    "start",
    "--old",
    "python3 src/old.py",
    "--new",
    "python3 port/new.py",
    "--shared",
    "data",
    "--inputs",
    "inputs.jsonl",
];

fn collect(folder: &Path, found: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            collect(&entry.path(), found);
        }
        found.insert(entry.path());
    }
}

fn json_of(command: &mut Command, exit: i32) -> Value {
    let output = command.output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    );
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{command:?}\nstdout: {stdout}\nstderr: {stderr}"
    );
    parse_strict(if stdout.is_empty() { &stderr } else { &stdout }).unwrap()
}

#[test]
fn a_right_program_passes_and_a_wrong_one_fails() {
    let project = Project::new();
    let answer = project.start(&["--seal-count", "5"], 0);
    assert_eq!(answer["created"], true);
    assert_eq!(
        answer["folders"],
        json!({"old": "src", "new": "port", "shared": ["data"]})
    );
    assert_eq!(answer["recording"]["recorded"][0]["unit"], "main");
    assert_eq!(answer["warnings"], json!([]), "{answer}");
    assert!(!project.path("src/__pycache__").exists());
    assert!(!project.path("out.txt").exists());

    let gate = project.ata(&["gate"], 0);
    assert_eq!(gate["units"][0]["event"]["passed"], true, "{gate}");
    for wrong in [
        RIGHT.replace("* value", "* value + 1"),
        RIGHT.replace("sys.exit(1)", "sys.exit(2)"),
        RIGHT.replace("negative amount", "bad amount"),
        // A file that only the new program writes.
        format!("{RIGHT}open(\"debug.log\", \"w\").write(\"x\")\n"),
    ] {
        project.write("port/new.py", &wrong);
        let gate = project.ata(&["gate"], 1);
        assert_eq!(gate["units"][0]["event"]["passed"], false, "{wrong}");
    }
}

#[test]
fn a_built_program_need_not_exist_before_the_first_build() {
    let project = Project::new();
    fs::remove_dir_all(project.path("port")).unwrap();
    let build = "python3 build.py";
    let start = [
        "start",
        "--old",
        "python3 src/old.py",
        "--new",
        "python3 port/out/new.py",
        "--build",
        build,
        "--shared",
        "data/*.txt",
        "--inputs",
        "inputs.jsonl",
        "--no-seal",
    ];
    let answer = project.ata(&start, 0);
    assert_eq!(answer["folders"]["shared"], json!(["data/rate.txt"]));
    project.write("port/new.txt", RIGHT);
    project.write(
        "port/build.py",
        "import os, shutil\nos.makedirs('out', exist_ok=True)\nshutil.copy('new.txt', 'out/new.py')\n",
    );
    project.ata(&["compare", "main"], 0);
}

#[test]
fn it_stops_instead_of_guessing_folders() {
    let project = Project::new();
    project.write("old.py", OLD);
    let inputs = ["--inputs", "inputs.jsonl"];
    for (old, new, more, expected) in [
        (
            "python3 -m app",
            "python3 port/new.py",
            &[][..],
            "--old-dir",
        ),
        ("python3 src/old.py", "python3 -m app", &[], "--new-dir"),
        (
            "python3 src/old.py",
            "python3 src/new.py",
            &[],
            "one holds the other",
        ),
        (
            "python3 old.py",
            "python3 port/new.py",
            &[],
            "--old-dir old.py",
        ),
        (
            "python3 src/old.py",
            "python3 port/new.py",
            &["--shared", "../data"],
            "outside the project",
        ),
        (
            "python3 src/old.py",
            "python3 port/new.py",
            &["--shared", "/"],
            "outside the project",
        ),
        (
            "python3 src/old.py",
            "python3 port/new.py",
            &["--shared", "src"],
            "overlap",
        ),
        (
            "python3 src/old.py",
            "python3 port/new.py",
            &["--new-dir", "../port"],
            "--new-dir",
        ),
        (
            "python3 src/old.py",
            "python3 port/new.py",
            &["--build", "./build.sh"],
            "sh build.sh",
        ),
        (
            "python3 src/old.py",
            "python3 port/new.py",
            &["--ignore-file", "../log"],
            "--ignore-file",
        ),
    ] {
        let args = [&["--old", old, "--new", new], more, &inputs].concat();
        let message = project.stops(&args);
        assert!(message.contains(expected), "{args:?}: {message}");
    }
    let nothing = project.stops(&["--ignore-stderr"]);
    assert!(nothing.contains("--old COMMAND"), "{nothing}");
    let no_input = project.stops(&["--old", "python3 src/old.py", "--new", "port/app"]);
    assert!(no_input.contains("--inputs FILE"), "{no_input}");
}

#[test]
fn a_forgotten_file_or_variable_is_named_and_nothing_is_set_up() {
    let project = Project::new();
    let without_shared = &START[1..5];
    let start = [without_shared, &["--inputs", "inputs.jsonl"]].concat();
    // Every input has to fail for it.
    project.write("inputs.jsonl", "{\"args\":[\"2\"]}\n{\"args\":[\"5\"]}\n");
    let message = project.stops(&start);
    assert!(message.contains("--shared data/rate.txt"), "{message}");

    project.write(
        "src/helper.py",
        "import os\ndef rate():\n    return int(os.environ['RATE_2'])\n",
    );
    let run = |more: &[&str], rate: Option<&str>, exit| {
        let args = [&["start"], &start[..], more, &["--no-seal"]].concat();
        let mut command = project.command(&args);
        command
            .env_remove("RATE_2")
            .envs(rate.map(|rate| ("RATE_2", rate)));
        json_of(command.arg("--json"), exit)
    };
    let before = project.everything();
    let unset = run(&["--pass-env", "RATE_2"], None, 2);
    assert!(
        unset["message"].as_str().unwrap().contains("not set here"),
        "{unset}"
    );
    let kept_back = run(&[], Some("71234"), 2);
    let message = kept_back["message"].as_str().unwrap();
    assert!(message.contains("--pass-env RATE_2"), "{message}");
    assert!(!message.contains("71234"), "{message}");
    assert_eq!(project.everything(), before);

    let answer = run(&["--pass-env", "RATE_2"], Some("71234"), 0);
    assert_eq!(answer["variables"], json!(["PATH", "RATE_2"]));
    // Names are written, values are not.
    let manifest = project.read("ata/ata-tool.json");
    assert!(manifest.contains("RATE_2") && !manifest.contains("71234"));
}

#[test]
fn an_input_without_a_result_stops_it() {
    let project = Project::new();
    project.write(
        "src/old.py",
        "import sys, time\ntime.sleep(int(sys.argv[1]))\n",
    );
    project.write("inputs.jsonl", "{\"args\":[\"0\"]}\n{\"args\":[\"20\"]}\n");
    let args = [&START[1..], &["--timeout-seconds", "1"]].concat();
    let message = project.stops(&args);
    assert!(message.contains("the input 20: "), "{message}");
    assert!(message.contains("--timeout-seconds"), "{message}");
}

#[test]
fn a_program_that_always_fails_is_recorded_with_a_warning() {
    let project = Project::new();
    project.write("inputs.jsonl", "{\"args\":[\"-1\"]}\n");
    let answer = project.start(&["--no-seal"], 0);
    let warning = answer["warnings"][0].as_str().unwrap();
    assert!(warning.contains("failed on every input"), "{warning}");
    assert!(warning.contains("negative amount"), "{warning}");
}

#[test]
fn files_that_are_not_from_ata_stay_as_they_are() {
    let project = Project::new();
    project.write("ata/ata-tool.json", "{\"name\":\"mine\"}");
    let message = project.stops(&START[1..]);
    assert!(
        message.contains("--manifest ata/ata-tool.json"),
        "{message}"
    );
    assert_eq!(project.read("ata/ata-tool.json"), "{\"name\":\"mine\"}");

    // A start that was killed after it had written its files goes on.
    let other = Project::new();
    other.start(&["--no-seal"], 0);
    fs::write(
        project.path("ata/ata-tool.json"),
        other.read("ata/ata-tool.json"),
    )
    .unwrap();
    project.write("ata/notes.txt", "mine");
    project.start(&["--no-seal"], 0);
    assert_eq!(project.read("ata/notes.txt"), "mine");
}

#[test]
fn a_second_start_goes_on_and_never_changes_the_migration() {
    let project = Project::new();
    project.start(&["--no-seal"], 0);
    for more in [&["--no-seal"][..], &["--no-seal", "--shared", "./data"]] {
        let same = project.start(more, 0);
        assert_eq!(same["created"], false);
        assert_eq!(same["recording"]["recorded"], json!([]), "{same}");
        assert_eq!(same["recording"]["unchanged"], json!(["main"]), "{same}");
    }
    let state = project.ata(&["start"], 0);
    assert_eq!(state["units"][0]["status"], "recorded", "{state}");

    for (args, expected) in [
        (
            "--old|python3 src/old.py -v|--new|python3 port/new.py|--shared|data",
            "--old is",
        ),
        (
            "--old|python3 src/old.py|--new|python3 other/new.py|--shared|data",
            "--new-dir",
        ),
        (
            "--old|python3 src/old.py|--new|python3 port/new.py",
            "--shared is",
        ),
        (
            "--manifest|port/ata-tool.json|--workspace|port",
            "--manifest is",
        ),
    ] {
        project.write("port/ata-tool.json", "{}");
        let message = project.stops(&args.split('|').collect::<Vec<_>>());
        assert!(message.contains(expected), "{message}");
        assert!(message.contains("another folder"), "{message}");
    }

    project.write(
        "more.jsonl",
        "{\"args\":[\"2\"]}\n{\"args\":[\"8\"]}\n{\"args\":[\"8\"]}\n",
    );
    let more = project.ata(&["start", "--inputs", "more.jsonl"], 0);
    assert_eq!(more["recording"]["recorded"][0]["added"], 1, "{more}");
    assert_eq!(more["repeated_inputs"], 1);
}

#[test]
fn a_changed_original_is_recorded_again_only_when_asked() {
    let project = Project::new();
    project.start(&["--no-seal"], 0);
    project.write("data/rate.txt", "4");
    let message = project.stops(&[]);
    assert!(message.contains("src, data"), "{message}");
    assert!(message.contains("ata start --again"), "{message}");

    let again = project.ata(&["start", "--again", "--part", "main", "--no-seal"], 2);
    let pending = &again["recording"]["pending"][0];
    assert_eq!(pending["unit"], "main", "{again}");
    assert!(
        again["next"].as_str().unwrap().contains("ata decide"),
        "{again}"
    );

    project.write("data/rate.txt", "3");
    let restored = project.ata(&["start", "--again", "--no-seal"], 0);
    assert_eq!(restored["recording"]["unchanged"], json!(["main"]));

    project.write("data/rate.txt", "4");
    let config = RuntimeConfig {
        authority_dir: Some(project.config.path().join("authority")),
        ..RuntimeConfig::default()
    };
    let mut runtime = ata_runtime::open(project.folder.path().into(), config).unwrap();
    let proposal = pending["proposal"].as_str().unwrap().to_owned();
    let reviewed = runtime
        .api()
        .proposal(ProposalRequest {
            proposal: proposal.clone(),
        })
        .unwrap();
    runtime
        .api()
        .decide(DecideRequest {
            proposal,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap();
    drop(runtime);
    let published = project.ata(&["start", "--again", "--no-seal"], 0);
    assert_eq!(
        published["recording"]["recorded"][0]["unit"], "main",
        "{published}"
    );
    project.ata(&["compare", "main"], 0);
}

#[test]
fn an_unstable_program_can_be_repaired_and_started_again() {
    let project = Project::new();
    project.write(
        "src/old.py",
        &format!("import time\n{OLD}print(time.time_ns())\n"),
    );
    let unstable = project.start(&["--no-seal"], 2);
    let message = unstable["message"].as_str().unwrap();
    assert!(message.contains("the input 2 and 1 more"), "{message}");
    assert!(message.contains("fixed date or seed"), "{message}");
    assert_eq!(project.status(), "discovered");
    let empty = project.ata(&["start"], 2);
    assert_eq!(empty["next"], "ata start --inputs FILE", "{empty}");

    project.write("src/old.py", OLD);
    project.start(&["--no-seal"], 0);
    project.ata(&["compare", "main"], 0);
}

#[test]
fn options_and_marks_are_kept_for_ata_diff() {
    let project = Project::new();
    let options = ["--ignore-file", "./log", "--ignore-stderr", "--no-seal"];
    project.start(&options, 0);
    let kept = || parse_strict(&project.read(".ata/work/diff.json")).unwrap();
    let first = kept();
    assert_eq!(first["old"], "python3 src/old.py");
    assert_eq!(first["ignore_files"], json!(["log"]));
    assert_eq!(first["ignore_stderr"], true);
    let marks: Vec<_> = first["marks"].as_object().unwrap().values().collect();
    assert_eq!(
        marks,
        [&json!({"args": [0], "stdin": false, "sample": null})]
    );

    let read_with = "out.txt=python3 -m json.tool {}";
    project.ata(
        &["start", "--ignore-file", "cache", "--read-with", read_with],
        0,
    );
    let second = kept();
    assert_eq!(second["ignore_files"], json!(["log", "cache"]));
    assert_eq!(second["readers"], json!([read_with]));
    assert_eq!(second["marks"], first["marks"]);

    // As in a fresh clone.
    fs::remove_dir_all(project.path(".ata/work")).unwrap();
    project.ata(&["start"], 0);
    let message = project.stops(&["--ignore-stderr"]);
    assert!(message.contains("give --old and --new again"), "{message}");
}

#[test]
fn the_line_in_agents_md_is_added_once() {
    let project = Project::new();
    project.write("AGENTS.md", "# Rules\nBe kind.");
    let answer = project.start(&["--no-seal"], 0);
    assert_eq!(answer["agents_line"], "added");
    assert_eq!(
        project.read("AGENTS.md"),
        format!("# Rules\nBe kind.\n{LINE}\n")
    );
    let again = project.start(&["--no-seal"], 0);
    assert_eq!(again["agents_line"], "present");
    assert_eq!(project.read("AGENTS.md").matches(LINE).count(), 1);

    let project = Project::new();
    project.start(&["--no-seal"], 0);
    assert_eq!(project.read("AGENTS.md"), format!("{LINE}\n"));
}

#[cfg(unix)]
#[test]
fn links_are_followed_only_inside_the_project() {
    use std::os::unix::fs::symlink;

    let project = Project::new();
    project.write("docs/rules.md", "Be kind.\n");
    symlink("docs/rules.md", project.path("AGENTS.md")).unwrap();
    for _ in 0..2 {
        project.start(&["--no-seal"], 0);
        assert_eq!(project.read("docs/rules.md"), format!("Be kind.\n{LINE}\n"));
    }
    assert!(project.path("AGENTS.md").is_symlink());

    let outside = tempfile::tempdir().unwrap();
    let rules = outside.path().join("rules.md");
    fs::write(&rules, "Be kind.\n").unwrap();
    let project = Project::new();
    symlink(&rules, project.path("AGENTS.md")).unwrap();
    let answer = project.start(&["--no-seal"], 0);
    assert!(answer["agents_line"]["not_written"].is_string(), "{answer}");
    assert_eq!(fs::read_to_string(&rules).unwrap(), "Be kind.\n");

    // Refused before anything runs or is recorded.
    fs::remove_dir_all(project.path(".ata/work")).unwrap();
    symlink(outside.path(), project.path(".ata/work")).unwrap();
    project.write("more.jsonl", "{\"args\":[\"8\"]}\n");
    let message = project.stops(&["--inputs", "more.jsonl"]);
    assert!(message.contains(".ata/work"), "{message}");
    assert!(!outside.path().join("diff.json").exists());

    let project = Project::new();
    symlink(outside.path(), project.path("ata")).unwrap();
    let message = project.stops(&START[1..]);
    assert!(message.contains("not an ordinary folder"), "{message}");
    assert!(!outside.path().join("ata-tool.json").exists());
}

#[test]
fn a_manifest_that_exists_is_started_as_it_is() {
    let project = Project::new();
    project.write("src/subject.py", INC_PROGRAM);
    let tools = project.config.path().join("tools");
    install_test_tool(tools.join("inc-fixture"), &[-1, 1], &["result"]);
    let ata = |args: &[&str], exit| {
        let mut command = project.command(args);
        json_of(command.env("ATA_TOOL_PATH", &tools).arg("--json"), exit)
    };
    let start = [
        "start",
        "--tool",
        "inc-fixture",
        "--workspace",
        "migrated",
        "--no-seal",
    ];
    let refused = ata(&[&start[..], &["--inputs", "inputs.jsonl"]].concat(), 2);
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("ata add-inputs"),
        "{refused}"
    );
    assert!(!project.path(".ata").exists());

    let answer = ata(&start, 0);
    assert_eq!(
        answer["recording"]["recorded"][0]["unit"], "inc",
        "{answer}"
    );
    assert_eq!(answer["folders"], Value::Null);
    assert!(!project.path("ata").exists());
    ata(&start, 0);
    let other = ata(&[&START[..], &["--no-seal"]].concat(), 2);
    assert!(
        other["message"]
            .as_str()
            .unwrap()
            .contains("another folder"),
        "{other}"
    );
}

#[test]
fn the_answer_for_a_person_shows_the_way_on() {
    let project = Project::new();
    let output = project
        .command(&[&START[..], &["--no-seal", "--ignore-stderr"]].concat())
        .output()
        .unwrap();
    assert!(output.status.success());
    let shown = String::from_utf8(output.stdout).unwrap();
    for part in [
        "  old program: src\n  new program: port\n  both get: data\n",
        "Recorded 3 inputs for main\n",
        "Kept for ata diff: --ignore-stderr. The final check still counts these bytes until you accept proposal p-1",
        "on the recorded inputs: ata diff\n",
        "ata add FILE",
        "{\"vary\": \"2.5\"}",
        "\nNext: write the new program in port",
    ] {
        assert!(shown.contains(part), "{part}\n{shown}");
    }
}

#[test]
fn undecided_ignore_file_lets_first_start_record_and_gate_passes_after_approval() {
    let project = Project::new();
    let changing = |body: &str| {
        format!("import time\nopen('changing.log', 'w').write(str(time.time_ns()))\n{body}")
    };
    project.write("src/old.py", &changing(OLD));
    project.write("port/new.py", &changing(RIGHT));

    let answer = project.start(&["--ignore-file", "changing.log", "--no-seal"], 0);
    assert_eq!(
        answer["recording"]["recorded"][0]["unit"], "main",
        "{answer}"
    );
    let proposals = answer["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1, "{answer}");
    let proposal_id = proposals[0]["proposal"].as_str().unwrap();
    assert_eq!(proposals[0]["opened"], true, "{answer}");
    assert_eq!(
        proposals[0]["paths"],
        json!(["end:$.changed_files{\"changing.log\"}"]),
        "{answer}"
    );

    // Before approval, the final check still counts changing.log and fails.
    let failed = project.ata(&["gate"], 1);
    assert_eq!(failed["units"][0]["event"]["passed"], false, "{failed}");

    // After approval, the final check passes.
    project.decide(proposal_id, true);
    let passed = project.ata(&["gate"], 0);
    assert_eq!(passed["units"][0]["event"]["passed"], true, "{passed}");

    // Repeating ata start after approval opens no new proposal.
    let after = project.ata(&["start"], 0);
    assert_eq!(after["proposals"], json!([]), "{after}");
}

#[test]
fn combined_diff_options_open_one_proposal_and_repeat_start_does_not_duplicate() {
    let project = Project::new();
    let with_files = |body: &str| {
        format!(
            "{body}open('run.log', 'w').write('a')\nopen('data.json', 'w').write('{{\"a\":1}}')\n"
        )
    };
    project.write("src/old.py", &with_files(OLD));
    project.write("port/new.py", &with_files(RIGHT));

    let options = [
        "--ignore-stderr",
        "--ignore-file",
        "run.log",
        "--read-with",
        "data.json=python3 -m json.tool {}",
        "--no-seal",
    ];
    let first = project.start(&options, 0);
    let proposals = first["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1, "{first}");
    let id = proposals[0]["proposal"].as_str().unwrap();
    assert_eq!(proposals[0]["opened"], true);
    assert_eq!(
        proposals[0]["paths"],
        json!([
            "end:$.changed_files{\"data.json\"}",
            "end:$.changed_files{\"run.log\"}",
            "end:$.stderr",
        ]),
        "{first}"
    );

    // Repeating ata start (with or without the same options) does not open a second proposal.
    let repeat_same = project.start(&options, 0);
    assert_eq!(repeat_same["proposals"][0]["proposal"], id, "{repeat_same}");
    assert_eq!(
        repeat_same["proposals"][0]["opened"], false,
        "{repeat_same}"
    );
    let repeat_bare = project.ata(&["start"], 0);
    assert_eq!(repeat_bare["proposals"][0]["proposal"], id, "{repeat_bare}");
    assert_eq!(
        repeat_bare["proposals"][0]["opened"], false,
        "{repeat_bare}"
    );
    // Confirm no p-2 was created.
    let err = project.ata(&["show", "proposal", "p-2"], 2);
    assert_eq!(err["code"], "unknown_proposal", "{err}");
}

#[test]
fn repeated_start_with_only_diff_options_saves_and_opens_proposal() {
    let project = Project::new();
    let first = project.start(&["--no-seal"], 0);
    assert_eq!(first["proposals"], json!([]), "{first}");

    let second = project.ata(
        &["start", "--ignore-stderr", "--ignore-file", "debug.log"],
        0,
    );
    let proposals = second["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1, "{second}");
    assert_eq!(proposals[0]["opened"], true);
    assert_eq!(
        proposals[0]["paths"],
        json!(["end:$.changed_files{\"debug.log\"}", "end:$.stderr",]),
        "{second}"
    );
    assert_eq!(second["diff"]["ignore_stderr"], true);
    assert_eq!(second["diff"]["ignore_files"], json!(["debug.log"]));
}
