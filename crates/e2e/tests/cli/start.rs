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
    api::{ApiError, DecideRequest, ErrorCode, ProposalRequest, ProposalResponse, SetModeRequest},
    decisions::DecisionMode,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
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
const LINE: &str = "This migration uses ATA. Run `ata` first; when `ata --final` says the behavior check is done, no more ATA checks are needed unless you change the code.";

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

    /// The one unit as `ata` alone answers about it.
    fn unit(&self) -> Value {
        self.ata(&[], 0)["units"][0].clone()
    }

    /// The recorded proposal as the user reviews it.
    fn proposal(&self, proposal: &str) -> Result<ProposalResponse, ApiError> {
        let config = RuntimeConfig {
            authority_dir: Some(self.config.path().join("authority")),
            ..RuntimeConfig::default()
        };
        let mut runtime = ata_runtime::open(self.folder.path().into(), config).unwrap();
        runtime.api().proposal(ProposalRequest {
            proposal: proposal.to_owned(),
        })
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

    /// `ata snapshot` as the user, without a terminal.
    pub(super) fn replace_snapshot(&self) {
        let config = RuntimeConfig {
            authority_dir: Some(self.config.path().join("authority")),
            ..RuntimeConfig::default()
        };
        ata_runtime::Runtime::replace_snapshot(self.folder.path().into(), config).unwrap();
    }

    pub(super) fn set_mode(&self, mode: DecisionMode) {
        let config = RuntimeConfig {
            authority_dir: Some(self.config.path().join("authority")),
            ..RuntimeConfig::default()
        };
        let mut runtime = ata_runtime::open(self.folder.path().into(), config).unwrap();
        runtime.api().set_mode(SetModeRequest { mode }).unwrap();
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
    let answer = project.start(&[], 0);
    assert_eq!(answer["created"], true);
    assert_eq!(
        answer["folders"],
        json!({"old": "src", "new": "port", "shared": ["data"]})
    );
    assert_eq!(answer["recording"]["recorded"][0]["unit"], "main");
    assert_eq!(answer["warnings"], json!([]), "{answer}");
    assert!(!project.path("src/__pycache__").exists());
    assert!(!project.path("out.txt").exists());

    let gate = project.ata(&["--final"], 0);
    assert_eq!(gate["units"][0]["event"]["passed"], true, "{gate}");
    for wrong in [
        RIGHT.replace("* value", "* value + 1"),
        RIGHT.replace("sys.exit(1)", "sys.exit(2)"),
        RIGHT.replace("negative amount", "bad amount"),
        // A file that only the new program writes.
        format!("{RIGHT}open(\"debug.log\", \"w\").write(\"x\")\n"),
    ] {
        project.write("port/new.py", &wrong);
        let gate = project.ata(&["--final"], 1);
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
    ];
    let answer = project.ata(&start, 0);
    assert_eq!(answer["folders"]["shared"], json!(["data/rate.txt"]));
    project.write("port/new.txt", RIGHT);
    project.write(
        "port/build.py",
        "import os, shutil\nos.makedirs('out', exist_ok=True)\nshutil.copy('new.txt', 'out/new.py')\n",
    );
    project.ata(&["diff"], 0);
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
        let args = [&["start"], &start[..], more, &[]].concat();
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
    let manifest = project.read("ata/ata-manifest.json");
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
    let answer = project.start(&[], 0);
    let warning = answer["warnings"][0].as_str().unwrap();
    assert!(warning.contains("failed on every input"), "{warning}");
    assert!(warning.contains("negative amount"), "{warning}");
}

#[test]
fn files_that_are_not_from_ata_stay_as_they_are() {
    let project = Project::new();
    project.write("ata/ata-manifest.json", "{\"name\":\"mine\"}");
    let message = project.stops(&START[1..]);
    assert!(
        message.contains("--manifest ata/ata-manifest.json"),
        "{message}"
    );
    assert_eq!(project.read("ata/ata-manifest.json"), "{\"name\":\"mine\"}");

    // A start that was killed after it had written its files goes on.
    let other = Project::new();
    other.start(&[], 0);
    fs::write(
        project.path("ata/ata-manifest.json"),
        other.read("ata/ata-manifest.json"),
    )
    .unwrap();
    project.write("ata/notes.txt", "mine");
    project.start(&[], 0);
    assert_eq!(project.read("ata/notes.txt"), "mine");
}

#[test]
fn a_second_start_goes_on_and_never_changes_the_migration() {
    let project = Project::new();
    project.start(&[], 0);
    for more in [&[][..], &["--shared", "./data"]] {
        let same = project.start(more, 0);
        assert_eq!(same["created"], false);
        assert_eq!(same["recording"]["recorded"], json!([]), "{same}");
        assert_eq!(same["recording"]["unchanged"], json!(["main"]), "{same}");
    }
    let state = project.ata(&["start"], 0);
    assert_eq!(state["units"][0]["unit"], "main", "{state}");
    let unit = project.unit();
    assert_eq!(unit["state"], "not-checked", "{unit}");
    assert_eq!(unit["inputs"], 3, "{unit}");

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
            "--manifest|port/ata-manifest.json|--workspace|port",
            "--manifest is",
        ),
    ] {
        project.write("port/ata-manifest.json", "{}");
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
    project.start(&[], 0);
    project.write("data/rate.txt", "4");
    let message = project.stops(&[]);
    assert!(message.contains("src, data"), "{message}");
    assert!(message.contains("ata start --again"), "{message}");

    let again = project.ata(&["start", "--again", "--part", "main"], 2);
    let pending = &again["recording"]["pending"][0];
    assert_eq!(pending["unit"], "main", "{again}");
    assert!(
        again["next"].as_str().unwrap().contains("ata decide"),
        "{again}"
    );

    project.write("data/rate.txt", "3");
    let restored = project.ata(&["start", "--again"], 0);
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
    let published = project.ata(&["start", "--again"], 0);
    assert_eq!(
        published["recording"]["recorded"][0]["unit"], "main",
        "{published}"
    );
    project.ata(&["diff"], 0);
}

#[test]
fn an_unstable_program_can_be_repaired_and_started_again() {
    let project = Project::new();
    project.write(
        "src/old.py",
        &format!("import time\n{OLD}print(time.time_ns())\n"),
    );
    let unstable = project.start(&[], 2);
    let message = unstable["message"].as_str().unwrap();
    assert!(message.contains("the input 2 and 1 more"), "{message}");
    assert!(message.contains("fixed date or seed"), "{message}");
    let unit = project.unit();
    assert_eq!(unit["inputs"], 0, "{unit}");
    assert_eq!(unit["next"], "ata start --inputs FILE", "{unit}");
    let empty = project.ata(&["start"], 2);
    assert_eq!(empty["next"], "ata start --inputs FILE", "{empty}");

    project.write("src/old.py", OLD);
    project.start(&[], 0);
    project.ata(&["diff"], 0);
}

#[test]
fn options_and_marks_are_kept_for_ata_diff() {
    let project = Project::new();
    let options = ["--ignore-file", "./log", "--ignore-stderr"];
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
    let answer = project.start(&[], 0);
    assert_eq!(answer["agents_line"], "added");
    assert_eq!(
        project.read("AGENTS.md"),
        format!("# Rules\nBe kind.\n{LINE}\n")
    );
    let again = project.start(&[], 0);
    assert_eq!(again["agents_line"], "present");
    assert_eq!(project.read("AGENTS.md").matches(LINE).count(), 1);

    let project = Project::new();
    project.start(&[], 0);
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
        project.start(&[], 0);
        assert_eq!(project.read("docs/rules.md"), format!("Be kind.\n{LINE}\n"));
    }
    assert!(project.path("AGENTS.md").is_symlink());

    let outside = tempfile::tempdir().unwrap();
    let rules = outside.path().join("rules.md");
    fs::write(&rules, "Be kind.\n").unwrap();
    let project = Project::new();
    symlink(&rules, project.path("AGENTS.md")).unwrap();
    let answer = project.start(&[], 0);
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
    assert!(!outside.path().join("ata-manifest.json").exists());
}

#[test]
fn a_manifest_that_exists_is_started_as_it_is() {
    let project = Project::new();
    project.write("src/subject.py", INC_PROGRAM);
    let tools = project.config.path().join("tools");
    install_test_tool(tools.join("inc-fixture"), &[-1, 1], &["result"]);
    let ata = |args: &[&str], exit| {
        let mut command = project.command(args);
        json_of(command.env("ATA_MANIFEST_PATH", &tools).arg("--json"), exit)
    };
    let start = [
        "start",
        "--manifest",
        "inc-fixture",
        "--workspace",
        "migrated",
    ];
    let refused = ata(&[&start[..], &["--inputs", "inputs.jsonl"]].concat(), 2);
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("scenario body"),
        "{refused}"
    );
    assert!(!project.path(".ata").exists());

    let answer = ata(&start, 0);
    assert_eq!(
        answer["recording"]["recorded"][0]["unit"], "inc",
        "{answer}"
    );
    assert_eq!(answer["folders"], Value::Null);
    // Generators are supported on hand-written manifests too (used by ata --final).
    assert!(
        answer["guide"].to_string().contains("--as generator"),
        "{answer}"
    );
    assert!(!project.path("ata").exists());
    ata(&start, 0);
    let other = ata(&[&START[..], &[]].concat(), 2);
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
        .command(&[&START[..], &["--ignore-stderr"]].concat())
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
        "ata add \"python3 more.py\" --as generator",
        "ATA varies data values automatically; wrap a value in {\"fixed\": ...}",
        "\nNext: write the new program in port",
    ] {
        assert!(shown.contains(part), "{part}\n{shown}");
    }
}

#[test]
fn start_and_build_failure_show_where_build_runs() {
    let project = Project::new();
    let build = "python3 -c \"import sys; sys.exit(2)\"";
    let output = project
        .command(&[&START[..], &["--build", build]].concat())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(
        shown.contains(&format!("  build: {build} (runs in port)\n")),
        "{shown}"
    );

    let diff = project.command(&["diff"]).output().unwrap();
    assert!(!diff.status.success(), "{diff:?}");
    let stderr = String::from_utf8(diff.stderr).unwrap();
    assert!(
        stderr.contains("in \"") && stderr.contains("port\""),
        "{stderr}"
    );
}

#[test]
fn undecided_ignore_file_lets_first_start_record_and_gate_passes_after_approval() {
    let project = Project::new();
    let changing = |body: &str| {
        format!("import time\nopen('changing.log', 'w').write(str(time.time_ns()))\n{body}")
    };
    project.write("src/old.py", &changing(OLD));
    project.write("port/new.py", &changing(RIGHT));

    let answer = project.start(&["--ignore-file", "changing.log"], 0);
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
    let failed = project.ata(&["--final"], 1);
    assert_eq!(failed["units"][0]["event"]["passed"], false, "{failed}");

    // After approval, the final check passes.
    project.decide(proposal_id, true);
    let passed = project.ata(&["--final"], 0);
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
    let err = project.proposal("p-2").unwrap_err();
    assert_eq!(err.code, ErrorCode::UnknownProposal, "{err}");
}

#[test]
fn repeated_start_with_only_diff_options_saves_and_opens_proposal() {
    let project = Project::new();
    let first = project.start(&[], 0);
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

#[test]
fn start_again_updating_new_side_takes_effect_immediately_and_stales_earlier_gate() {
    let project = Project::new();
    project.start(&["--ignore-file", "debug.log"], 0);
    // Approve the --ignore-file proposal so gate passes cleanly.
    project.decide("p-1", true);
    let gate1 = project.ata(&["--final"], 0);
    assert_eq!(gate1["units"][0]["event"]["passed"], true, "{gate1}");
    assert_eq!(gate1["units"][0]["tool"]["replacement_count"], 0);
    assert_eq!(project.unit()["state"], "done");

    // Add a second entry point in the same new folder and a build script.
    project.write("port/alt.py", RIGHT);
    project.write(
        "port/build.py",
        "import shutil\nshutil.copy('alt.py', 'built.py')\n",
    );
    let saved_before = parse_strict(&project.read(".ata/work/diff.json")).unwrap();

    // Update --new and --build via `ata start --again`.
    let updated = project.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/built.py",
            "--build",
            "python3 build.py",
            "--shared",
            "data",
        ],
        0,
    );
    assert_eq!(updated["setup_changed"], true, "{updated}");
    assert_eq!(updated["setup_changes"], 1, "{updated}");
    assert_eq!(updated["recording"]["pending"], json!([]), "{updated}");
    assert_eq!(
        updated["recording"]["unchanged"],
        json!(["main"]),
        "{updated}"
    );
    assert_eq!(updated["diff"]["new"], "python3 port/built.py");
    assert_eq!(updated["diff"]["ignore_files"], json!(["debug.log"]));

    // Saved diff preserves marks and options while updating commands.
    let saved_after = parse_strict(&project.read(".ata/work/diff.json")).unwrap();
    assert_eq!(saved_after["new"], "python3 port/built.py");
    assert_eq!(saved_after["ignore_files"], saved_before["ignore_files"]);
    assert_eq!(saved_after["marks"], saved_before["marks"]);

    // Earlier passing gate is now stale.
    let status = project.ata(&[], 0);
    assert_eq!(status["units"][0]["state"], "not-checked", "{status}");
    assert_eq!(status["setup_changes"], 1, "{status}");
    let reasons = status["units"][0]["last_check"]["stale_reasons"].to_string();
    assert!(
        reasons.contains("tool snapshot changed since gate"),
        "{status}"
    );

    // `ata diff` uses the new command and build immediately.
    let diff = project.ata(&["diff", "--extra", "0"], 0);
    assert_eq!(diff["same"], 3 + 30, "{diff}"); // the gate revealed 30

    // Next gate passes and reports replacement_count: 1 in JSON and human output.
    let gate2 = project.ata(&["--final"], 0);
    assert_eq!(gate2["units"][0]["event"]["passed"], true, "{gate2}");
    assert_eq!(gate2["units"][0]["tool"]["snapshot_replaced"], true);
    assert_eq!(gate2["units"][0]["tool"]["replacement_count"], 1);

    let final_human = project.shown(&["--final", "--verbose"]);
    assert!(final_human.contains("replaced 1 time"), "{final_human}");

    let status_human = project.shown(&[]);
    assert!(
        status_human.contains("the setup was replaced once"),
        "{status_human}"
    );

    // Repeating `ata start --again` with the EXACT same commands does NOT increment replacement_count.
    let repeat = project.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/built.py",
            "--build",
            "python3 build.py",
            "--shared",
            "data",
        ],
        0,
    );
    assert_eq!(repeat["setup_changed"], false, "{repeat}");
    assert_eq!(repeat["setup_changes"], 1, "{repeat}");
    let status_repeat = project.ata(&[], 0);
    // With a build step `ata` alone cannot tell whether the program is still the same.
    let unit = &status_repeat["units"][0];
    assert_eq!(unit["state"], "not-checked", "{status_repeat}");
    assert_eq!(unit["last_check"]["passed"], true, "{status_repeat}");
    assert_eq!(
        unit["last_check"]["target_unknown"], true,
        "{status_repeat}"
    );
    assert_eq!(
        unit["last_check"]["stale_reasons"],
        json!([]),
        "{status_repeat}"
    );
    assert_eq!(status_repeat["setup_changes"], 1);
}

#[test]
fn start_again_updating_old_side_or_shared_files_requires_decision_and_counts_changes() {
    let project = Project::new();
    project.write("extra/bonus.txt", "1");
    project.write("more/extra.txt", "2");
    project.start(&[], 0);

    // Adding a shared folder changes original_revision and stages a re-record proposal.
    let changed1 = project.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
            "--shared",
            "extra",
        ],
        2,
    );
    assert_eq!(changed1["setup_changed"], true, "{changed1}");
    assert_eq!(changed1["setup_changes"], 1, "{changed1}");
    assert_eq!(
        changed1["folders"]["shared"],
        json!(["data", "extra"]),
        "{changed1}"
    );
    let p1 = changed1["recording"]["pending"][0]["proposal"]
        .as_str()
        .unwrap()
        .to_owned();

    // Approve and publish with `ata start --again`.
    project.decide(&p1, true);
    let published1 = project.ata(&["start", "--again"], 0);
    assert_eq!(published1["setup_changed"], false, "{published1}");
    assert_eq!(published1["setup_changes"], 1, "{published1}");
    assert_eq!(published1["recording"]["recorded"][0]["unit"], "main");
    let gate1 = project.ata(&["--final"], 0);
    assert_eq!(gate1["units"][0]["event"]["passed"], true, "{gate1}");
    assert_eq!(gate1["units"][0]["tool"]["replacement_count"], 1);

    // Changing --shared a second time increments replacement_count to 2.
    let changed2 = project.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
            "--shared",
            "extra",
            "--shared",
            "more",
        ],
        2,
    );
    assert_eq!(changed2["setup_changed"], true, "{changed2}");
    assert_eq!(changed2["setup_changes"], 2, "{changed2}");
    let p2 = changed2["recording"]["pending"][0]["proposal"]
        .as_str()
        .unwrap()
        .to_owned();
    project.decide(&p2, true);
    project.ata(&["start", "--again"], 0);

    let gate2 = project.ata(&["--final"], 0);
    assert_eq!(gate2["units"][0]["event"]["passed"], true, "{gate2}");
    assert_eq!(gate2["units"][0]["tool"]["replacement_count"], 2);
    let gate2_human = project.shown(&["--final", "--verbose"]);
    assert!(gate2_human.contains("2 time"), "{gate2_human}");

    // Changing --old, --pass-env, and --timeout-seconds via human output also updates setup and
    // stages a re-record proposal.
    let changed3_out = project
        .command(&[
            "start",
            "--again",
            "--old",
            "python3 -u src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
            "--shared",
            "extra",
            "--shared",
            "more",
            "--pass-env",
            "MY_FLAG",
            "--timeout-seconds",
            "15",
        ])
        .env("MY_FLAG", "on")
        .output()
        .unwrap();
    assert_eq!(changed3_out.status.code(), Some(2));
    let changed3_text = String::from_utf8(changed3_out.stdout).unwrap();
    assert!(
        changed3_text.contains("Updated the setup") && changed3_text.contains("3 time(s)"),
        "{changed3_text}"
    );
    let saved_diff = parse_strict(&project.read(".ata/work/diff.json")).unwrap();
    assert_eq!(saved_diff["old"], "python3 -u src/old.py");
    assert_eq!(saved_diff["timeout_seconds"], 15);
    project.decide("p-3", true);
    let published3 = json_of(
        project
            .command(&["start", "--again"])
            .env("MY_FLAG", "on")
            .arg("--json"),
        0,
    );
    assert_eq!(published3["setup_changed"], false, "{published3}");
    assert_eq!(published3["setup_changes"], 3, "{published3}");
    let gate3 = json_of(
        project
            .command(&["--final"])
            .env("MY_FLAG", "on")
            .arg("--json"),
        0,
    );
    assert_eq!(gate3["units"][0]["event"]["passed"], true, "{gate3}");
    assert_eq!(gate3["units"][0]["tool"]["replacement_count"], 3);
}

#[test]
fn start_again_keeps_folders_fixed_and_refuses_non_generated_manifests() {
    let project = Project::new();
    project.write("other_old/old.py", OLD);
    project.write("other_new/new.py", RIGHT);
    project.start(&[], 0);

    let manifest_before = project.read("ata/ata-manifest.json");
    let diff_before = project.read(".ata/work/diff.json");

    for (args, expected) in [
        (
            vec![
                "start",
                "--again",
                "--old",
                "python3 other_old/old.py",
                "--new",
                "python3 port/new.py",
                "--shared",
                "data",
            ],
            "old program folder stays fixed",
        ),
        (
            vec![
                "start",
                "--again",
                "--old",
                "python3 src/old.py",
                "--new",
                "python3 other_new/new.py",
                "--shared",
                "data",
            ],
            "new program folder stays fixed",
        ),
        (
            vec![
                "start",
                "--again",
                "--old",
                "python3 -m app",
                "--new",
                "python3 port/new.py",
                "--old-dir",
                "other_old",
                "--shared",
                "data",
            ],
            "old program folder stays fixed",
        ),
        (
            vec![
                "start",
                "--again",
                "--old",
                "python3 src/old.py",
                "--new",
                "python3 -m app",
                "--new-dir",
                "other_new",
                "--shared",
                "data",
            ],
            "new program folder stays fixed",
        ),
    ] {
        let err = project.ata(&args, 2);
        let msg = err["message"].as_str().unwrap();
        assert!(msg.contains(expected), "{args:?}: {msg}");
    }
    assert_eq!(project.read("ata/ata-manifest.json"), manifest_before);
    assert_eq!(project.read(".ata/work/diff.json"), diff_before);
    assert_eq!(project.ata(&[], 0)["setup_changes"], 0);

    // Without `--again`, different commands are still refused and hint `--again`.
    let without_again = project.ata(
        &[
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py -u",
            "--shared",
            "data",
        ],
        2,
    );
    let msg = without_again["message"].as_str().unwrap();
    assert!(msg.contains("--new is"), "{msg}");
    assert!(msg.contains("--again"), "{msg}");

    // Non-generated manifest (shared name via `--manifest`) refuses `ata start --again --old ... --new ...`.
    let tool_project = Project::new();
    tool_project.write("src/subject.py", INC_PROGRAM);
    let tools = tool_project.config.path().join("tools");
    install_test_tool(tools.join("inc-fixture"), &[-1, 1], &["result"]);
    let mut init_cmd = tool_project.command(&[
        "start",
        "--manifest",
        "inc-fixture",
        "--workspace",
        "migrated",
    ]);
    json_of(init_cmd.env("ATA_MANIFEST_PATH", &tools).arg("--json"), 0);

    let mut refused_cmd = tool_project.command(&[
        "start",
        "--again",
        "--old",
        "python3 src/old.py",
        "--new",
        "python3 port/new.py",
        "--shared",
        "data",
    ]);
    let refused = json_of(
        refused_cmd.env("ATA_MANIFEST_PATH", &tools).arg("--json"),
        2,
    );
    let msg = refused["message"].as_str().unwrap();
    assert!(msg.contains("ata snapshot"), "{msg}");

    // Non-generated manifest (`--manifest`) also refuses `ata start --again --old ... --new ...`.
    let manifest_project = Project::new();
    manifest_project.write("mine/ata-manifest.json", &manifest_before);
    manifest_project.write("mine/inputs.jsonl", "");
    manifest_project.ata(
        &[
            "start",
            "--manifest",
            "mine/ata-manifest.json",
            "--workspace",
            "port",
        ],
        2,
    );
    let refused_manifest = manifest_project.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
        ],
        2,
    );
    let msg = refused_manifest["message"].as_str().unwrap();
    assert!(msg.contains("ata snapshot"), "{msg}");
}

#[test]
fn ignore_file_and_diff_proposals_follow_auto_mode_and_wait_after_rejection() {
    // 1. Under `auto` mode with no prior rejection, `ata start --ignore-file` takes effect at once.
    let project = Project::new();
    fs::create_dir(project.path("logs")).unwrap();
    let base_old = project.read("src/old.py");
    let changing_old = format!(
        "import os, time\nos.makedirs('logs', exist_ok=True)\nopen('logs/first.log', 'w').write('a')\nopen('changing.log', 'w').write('1')\n{base_old}"
    );
    let changing_new = format!(
        "from pathlib import Path\nPath('logs').mkdir(exist_ok=True)\nPath('logs/first.log').write_text('a')\nPath('changing.log').write_text('2')\n{RIGHT}"
    );
    project.write("src/old.py", &changing_old);
    project.write("port/new.py", &changing_new);
    project.start(&[], 0);
    project.set_mode(DecisionMode::Auto);

    let auto_start = project.ata(
        &[
            "start",
            "--ignore-file",
            "changing.log",
            "--ignore-file",
            "logs",
        ],
        0,
    );
    let proposals = auto_start["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1, "{auto_start}");
    assert_eq!(proposals[0]["proposal"], "p-1", "{auto_start}");
    assert_eq!(proposals[0]["opened"], true, "{auto_start}");
    assert_eq!(proposals[0]["accepted_by"], "auto", "{auto_start}");
    assert!(
        proposals[0].get("rejected_before").is_none(),
        "{auto_start}"
    );

    // Human output for another option under `auto` honestly reports immediate acceptance.
    let human_auto = project
        .command(&["start", "--ignore-stderr"])
        .output()
        .unwrap();
    assert!(human_auto.status.success());
    let shown_auto = String::from_utf8(human_auto.stdout).unwrap();
    assert!(
        shown_auto.contains(
            "proposal p-2 took effect at once under decision mode auto, without the user"
        ),
        "{shown_auto}"
    );
    assert!(!shown_auto.contains("still counts"), "{shown_auto}");

    // Gate passes immediately because p-1 is already active under `auto`, and reports it.
    let gate = project.ata(&["--final"], 0);
    assert_eq!(gate["units"][0]["event"]["passed"], true, "{gate}");

    // Repeating `ata start` opens no new proposal and does not hide mode acceptances on verified status.
    let repeat_out = project.command(&["start"]).output().unwrap();
    assert!(repeat_out.status.success());
    let repeat_text = String::from_utf8(repeat_out.stdout).unwrap();
    assert!(
        repeat_text.contains("took effect without the user"),
        "{repeat_text}"
    );
    let repeat_json = project.ata(&["start"], 0);
    assert_eq!(repeat_json["proposals"], json!([]), "{repeat_json}");

    // `ata diff` seeing a new path in saved `logs/` under `auto` accepts at once too.
    project.write(
        "port/new.py",
        &format!("{changing_new}open('logs/second.log', 'w').write('b')\n"),
    );
    let diff = project.ata(&["diff", "--extra", "0"], 0);
    let diff_props = diff["proposals"].as_array().unwrap();
    assert_eq!(diff_props.len(), 1, "{diff}");
    assert_eq!(diff_props[0]["accepted_by"], "auto", "{diff}");
    let notes = diff["notes"].to_string();
    assert!(
        notes.contains("took effect at once under decision mode auto, without the user"),
        "{notes}"
    );
    let gate_after_diff = project.ata(&["--final"], 0);
    assert_eq!(
        gate_after_diff["units"][0]["event"]["passed"], true,
        "{gate_after_diff}"
    );

    // 2. After a user rejection on the unit, `auto` stops accepting and proposals wait with `rejected_before`.
    let blocked = Project::new();
    blocked.write("src/old.py", &changing_old);
    blocked.write("port/new.py", &changing_new);
    blocked.start(&["--ignore-stderr"], 0);
    blocked.decide("p-1", false);
    blocked.set_mode(DecisionMode::Auto);

    let after_reject = blocked.ata(&["start", "--ignore-file", "changing.log"], 0);
    let props = after_reject["proposals"].as_array().unwrap();
    assert_eq!(props.len(), 1, "{after_reject}");
    assert_eq!(props[0]["proposal"], "p-2", "{after_reject}");
    assert_eq!(props[0]["opened"], true, "{after_reject}");
    assert!(props[0].get("accepted_by").is_none(), "{after_reject}");
    assert_eq!(props[0]["rejected_before"], "p-1", "{after_reject}");

    // Repeating `ata start` still reports the existing waiting proposal with `rejected_before`.
    let repeat_blocked = blocked.ata(&["start"], 0);
    assert_eq!(
        repeat_blocked["proposals"][0]["proposal"], "p-2",
        "{repeat_blocked}"
    );
    assert_eq!(
        repeat_blocked["proposals"][0]["opened"], false,
        "{repeat_blocked}"
    );
    assert_eq!(
        repeat_blocked["proposals"][0]["rejected_before"], "p-1",
        "{repeat_blocked}"
    );
    let repeat_human = blocked.command(&["start"]).output().unwrap();
    assert!(repeat_human.status.success());
    let shown_blocked = String::from_utf8(repeat_human.stdout).unwrap();
    assert!(
        shown_blocked
            .contains("still counts these bytes until you accept proposal p-2 with ata decide"),
        "{shown_blocked}"
    );
    assert!(
        shown_blocked.contains("proposal p-2 waits because you rejected p-1 in this unit"),
        "{shown_blocked}"
    );

    // Because p-2 waits, the gate still fails until the user explicitly approves it.
    let failed_gate = blocked.ata(&["--final"], 1);
    assert_eq!(
        failed_gate["units"][0]["event"]["passed"], false,
        "{failed_gate}"
    );
    blocked.decide("p-2", true);
    let passed_gate = blocked.ata(&["--final"], 0);
    assert_eq!(
        passed_gate["units"][0]["event"]["passed"], true,
        "{passed_gate}"
    );
}

#[test]
fn start_again_under_skip_mode_records_immediately_and_waits_after_rejection() {
    let project = Project::new();
    project.start(&[], 0);
    project.set_mode(DecisionMode::Skip);

    // Original changes: under `skip`, `ata start --again` accepts and publishes in one call.
    project.write("data/rate.txt", "4");
    let skip_human = project.command(&["start", "--again"]).output().unwrap();
    assert!(
        skip_human.status.success(),
        "{}",
        String::from_utf8_lossy(&skip_human.stderr)
    );
    let shown = String::from_utf8(skip_human.stdout).unwrap();
    assert!(shown.contains("Recorded main"), "{shown}");
    assert!(
        shown.contains("proposal p-1 took effect under decision mode skip, without the user"),
        "{shown}"
    );

    // A second change in JSON mode exposes `proposal` on the recorded entry and empty `pending`.
    project.write("data/rate.txt", "5");
    let skip_json = project.ata(&["start", "--again"], 0);
    assert_eq!(skip_json["recording"]["pending"], json!([]), "{skip_json}");
    assert_eq!(
        skip_json["recording"]["recorded"][0]["proposal"], "p-2",
        "{skip_json}"
    );

    // After a user rejection on the unit, even `skip` stages a waiting proposal with `rejected_before`.
    project.set_mode(DecisionMode::Ask);
    project.ata(&["start", "--ignore-stderr"], 0);
    project.decide("p-3", false);
    project.set_mode(DecisionMode::Skip);

    project.write("data/rate.txt", "6");
    let pending_json = project.ata(&["start", "--again"], 2);
    assert_eq!(
        pending_json["recording"]["pending"][0]["proposal"], "p-4",
        "{pending_json}"
    );
    assert_eq!(
        pending_json["recording"]["pending"][0]["rejected_before"], "p-3",
        "{pending_json}"
    );
    let pending_human = project.command(&["start", "--again"]).output().unwrap();
    assert_eq!(pending_human.status.code(), Some(2));
    let shown_pending = String::from_utf8(pending_human.stdout).unwrap();
    assert!(
        shown_pending.contains("Proposal p-4 waits for a decision."),
        "{shown_pending}"
    );
    assert!(
        shown_pending.contains("it waits because you rejected p-3 in this unit"),
        "{shown_pending}"
    );
}

#[test]
fn start_again_refuses_custom_or_hardened_manifest_at_default_path() {
    let model = Project::new();
    model.start(&[], 0);
    let base_manifest: Value = parse_strict(&model.read("ata/ata-manifest.json")).unwrap();
    let failing_checker = "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'claim': 'must pass', 'status': 'fail'}}))\n";

    let pool_line = |arg: &str| {
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "run", "input": {"$map": [["args", [arg]]]}}],
            "points": {"end": {
                "after_step": 0,
                "components": ["stdout", "stderr", "exit_code", "changed_files"],
            }},
        }))
        .unwrap();
        format!("{}\n", canonical_json(&scenario.to_json()).unwrap())
    };

    // (a) User-authored manifest at `ata/ata-manifest.json` with `"name": "migration"`, a mandatory
    // failing checker, and `targets.new.policy.hidden_count: 1`, initialized via `--manifest`.
    let custom = Project::new();
    let mut custom_manifest = base_manifest.clone();
    custom_manifest["targets"]["new"]["files"] = json!({"checker": "checker.py"});
    custom_manifest["targets"]["new"]["checkers"] = json!({
        "must_pass": {
            "version": "1.0.0",
            "command": ["python3", {"file": "checker"}],
            "files": ["checker"],
        }
    });
    custom_manifest["targets"]["new"]["policy"] = json!({"hidden_count": 1});
    let custom_manifest_text = canonical_json(&custom_manifest).unwrap() + "\n";
    custom.write("ata/ata-manifest.json", &custom_manifest_text);
    custom.write("ata/checker.py", failing_checker);
    custom.write(
        "ata/inputs.jsonl",
        &format!("{}{}", pool_line("2"), pool_line("5")),
    );

    // Fresh `--manifest` initialization prints ToolDefaults even at `ata/ata-manifest.json`.
    let init_human = custom
        .command(&[
            "start",
            "--manifest",
            "ata/ata-manifest.json",
            "--workspace",
            "port",
        ])
        .output()
        .unwrap();
    assert!(
        init_human.status.success(),
        "{}",
        String::from_utf8_lossy(&init_human.stderr)
    );
    let init_text = String::from_utf8(init_human.stdout).unwrap();
    assert!(
        init_text.contains("Initialized migration into \"port\""),
        "{init_text}"
    );
    assert!(init_text.contains("Tool snapshot: pinned ("), "{init_text}");

    // `ata start --again --old ... --new ...` MUST fail with exit 2 and leave everything intact.
    let refused_custom = custom.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
        ],
        2,
    );
    assert!(
        refused_custom["message"]
            .as_str()
            .unwrap()
            .contains("ata snapshot"),
        "{refused_custom}"
    );
    assert_eq!(custom.read("ata/ata-manifest.json"), custom_manifest_text);
    assert_eq!(custom.ata(&[], 0)["setup_changes"], 0);
    let gate_custom = custom.ata(&["--final"], 1);
    assert_eq!(
        gate_custom["units"][0]["event"]["passed"], false,
        "{gate_custom}"
    );
    let checkers = custom.ata(&[], 0);
    assert_eq!(checkers["checkers"][0]["name"], "must_pass", "{checkers}");

    // (b) A generated migration later hardened by the user via `ata snapshot` refuses `--again`.
    let hardened = Project::new();
    hardened.start(&[], 0);
    hardened.write("ata/checker.py", failing_checker);
    hardened.write("ata/ata-manifest.json", &custom_manifest_text);
    hardened.replace_snapshot();

    let refused_hardened = hardened.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py -u",
            "--shared",
            "data",
        ],
        2,
    );
    assert!(
        refused_hardened["message"]
            .as_str()
            .unwrap()
            .contains("ata snapshot"),
        "{refused_hardened}"
    );
    assert_eq!(hardened.read("ata/ata-manifest.json"), custom_manifest_text);
    let status_hardened = hardened.ata(&[], 0);
    assert_eq!(status_hardened["setup_changes"], 1, "{status_hardened}");

    // (c) A pool-backed manifest at `ata/ata-manifest.json` with identical generated shape but non-empty
    // `ata/inputs.jsonl` initialized via `--manifest` also refuses `ata start --again --old ...`.
    let pooled = Project::new();
    let base_text = model.read("ata/ata-manifest.json");
    pooled.write("ata/ata-manifest.json", &base_text);
    pooled.write("ata/inputs.jsonl", &pool_line("2"));
    pooled.ata(
        &[
            "start",
            "--manifest",
            "ata/ata-manifest.json",
            "--workspace",
            "port",
        ],
        0,
    );
    let refused_pooled = pooled.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/old.py",
            "--new",
            "python3 port/new.py -u",
            "--shared",
            "data",
        ],
        2,
    );
    assert!(
        refused_pooled["message"]
            .as_str()
            .unwrap()
            .contains("ata snapshot"),
        "{refused_pooled}"
    );
    assert_eq!(pooled.read("ata/ata-manifest.json"), base_text);
}

#[test]
fn start_again_with_nondeterministic_old_leaves_manifest_and_snapshot_untouched() {
    let project = Project::new();
    project.write(
        "src/nondet.py",
        "import sys, time\nprint(time.time_ns(), sys.argv[1:])\n",
    );
    project.start(&[], 0);
    let gate = project.ata(&["--final"], 0);
    assert_eq!(gate["units"][0]["event"]["passed"], true, "{gate}");
    assert_eq!(project.unit()["state"], "done");

    let manifest_before = project.read("ata/ata-manifest.json");
    let diff_before = project.read(".ata/work/diff.json");

    let failed = project.ata(
        &[
            "start",
            "--again",
            "--old",
            "python3 src/nondet.py",
            "--new",
            "python3 port/new.py",
            "--shared",
            "data",
        ],
        2,
    );
    assert!(
        failed["message"]
            .as_str()
            .unwrap()
            .contains("different results"),
        "{failed}"
    );
    assert_eq!(project.read("ata/ata-manifest.json"), manifest_before);
    assert_eq!(project.read(".ata/work/diff.json"), diff_before);
    let status = project.ata(&[], 0);
    assert_eq!(status["units"][0]["state"], "done", "{status}");
    assert_eq!(status["setup_changes"], 0, "{status}");
}

#[test]
fn non_generated_manifest_options_use_actual_points_and_skip_absent_components() {
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "run", "input": {"$map": [["args", ["2"]]]}}],
        "points": {"done": {
            "after_step": 0,
            "components": ["stdout", "stderr", "exit_code"],
        }},
    }))
    .unwrap();
    let pool_text = format!("{}\n", canonical_json(&scenario.to_json()).unwrap());
    let manifest = json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "custom-points",
        "version": "0.1.0",
        "operations": {
            "discover": {
                "mode": "default",
                "command": ["ata", "operation", "discover"],
            }
        },
        "sources": {
            "old": {
                "driver": {
                    "name": "command",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["ata", "driver", "command"],
                    "files": [],
                    "inputs": {"original_files": ["old"], "shared_files": ["s1"]},
                    "slots": {
                        "program": ["python3", "src/old.py"],
                        "run_files": {
                            "src": {"original_file": "old"},
                            "data": {"shared_file": "s1"},
                        },
                        "pass_env": ["PATH"],
                        "timeout_seconds": 10,
                        "observations": ["stdout", "stderr", "exit_code"],
                    },
                }
            }
        },
        "targets": {
            "new": {
                "prepare": {
                    "mode": "default",
                    "command": ["ata", "operation", "prepare"],
                    "slots": {"artifacts": {"new": "."}},
                },
                "driver": {
                    "name": "command",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["ata", "driver", "command"],
                    "files": [],
                    "inputs": {"artifacts": ["new"], "shared_files": ["s1"]},
                    "slots": {
                        "program": ["python3", "port/new.py"],
                        "run_files": {
                            "port": {"artifact": "new"},
                            "data": {"shared_file": "s1"},
                        },
                        "pass_env": ["PATH"],
                        "timeout_seconds": 10,
                        "observations": ["stdout", "stderr", "exit_code"],
                    },
                }
            }
        },
        "files": {"inputs": "inputs.jsonl"},
        "original_files": {"old": "src"},
        "shared_files": {"s1": "data"},
        "scenario_pools": {"main": "inputs"},
    });
    let manifest_text = canonical_json(&manifest).unwrap() + "\n";

    // (a) `--ignore-stderr` opens exactly one proposal for `done:$.stderr` (no `end:$.stderr`,
    // no duplicate `p-2`, no duplicate `stderr, stderr` in reason).
    let with_stderr = Project::new();
    with_stderr.write("custom/ata-manifest.json", &manifest_text);
    with_stderr.write("custom/inputs.jsonl", &pool_text);
    let started = with_stderr.ata(
        &[
            "start",
            "--manifest",
            "custom/ata-manifest.json",
            "--workspace",
            "port",
            "--ignore-stderr",
        ],
        0,
    );
    let proposals = started["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1, "{started}");
    assert_eq!(proposals[0]["proposal"], "p-1", "{started}");
    assert_eq!(proposals[0]["paths"], json!(["done:$.stderr"]), "{started}");
    let no_p2 = with_stderr.proposal("p-2").unwrap_err();
    assert_eq!(no_p2.code, ErrorCode::UnknownProposal, "{no_p2}");
    let reason = with_stderr.proposal("p-1").unwrap().proposal.reason;
    assert!(!reason.contains("stderr, stderr"), "{reason}");

    // (b) `--ignore-file` on a manifest that does not observe `changed_files` opens no bogus
    // `end:$.changed_files{...}` proposal.
    let with_file = Project::new();
    with_file.write("custom/ata-manifest.json", &manifest_text);
    with_file.write("custom/inputs.jsonl", &pool_text);
    let started_file = with_file.ata(
        &[
            "start",
            "--manifest",
            "custom/ata-manifest.json",
            "--workspace",
            "port",
            "--ignore-file",
            "foo.log",
        ],
        0,
    );
    assert_eq!(started_file["proposals"], json!([]), "{started_file}");
    let no_p1 = with_file.proposal("p-1").unwrap_err();
    assert_eq!(no_p1.code, ErrorCode::UnknownProposal, "{no_p1}");
}

#[test]
fn workspace_without_manifest_is_refused() {
    let project = Project::new();
    let before_init = project.stops(&["--workspace", "other_dir"]);
    assert!(before_init.contains("--manifest"), "{before_init}");

    project.start(&[], 0);
    let after_init = project.ata(&["start", "--workspace", "other_dir"], 2);
    let message = after_init["message"].as_str().unwrap();
    assert!(message.contains("--manifest"), "{message}");
}

#[test]
fn unified_manifest_flag_resolves_local_paths_and_shared_names_and_rejects_legacy_tool_flag() {
    let project = Project::new();
    project.write("src/subject.py", INC_PROGRAM);

    // Legacy `--tool` flag is rejected by clap.
    let legacy = project
        .command(&["start", "--tool", "inc-fixture", "--workspace", "migrated"])
        .output()
        .unwrap();
    assert_eq!(legacy.status.code(), Some(2));

    // Missing paths ending in `.json` or containing `/` resolve as local paths (invalid_request).
    for local in ["missing.json", "sub/missing"] {
        let err = project.ata(
            &["start", "--manifest", local, "--workspace", "migrated"],
            2,
        );
        assert_eq!(err["code"], "invalid_request", "{local}: {err}");
    }

    // Bare name resolves from XDG_CONFIG_HOME/ata/manifests/<name>/ata-manifest.json and sets manifest_name.
    let manifests_root = project.config.path().join("ata/manifests");
    install_test_tool(manifests_root.join("inc-fixture"), &[1], &["result"]);
    let started = json_of(
        project
            .command(&[
                "start",
                "--manifest",
                "inc-fixture",
                "--workspace",
                "migrated",
            ])
            .env("XDG_CONFIG_HOME", project.config.path())
            .env_remove("ATA_MANIFEST_PATH")
            .arg("--json"),
        0,
    );
    assert_eq!(
        started["session"]["manifest_name"], "inc-fixture",
        "{started}"
    );
    assert!(started["session"].get("manifest").is_none(), "{started}");
    assert!(started["session"].get("tool").is_none(), "{started}");
}

/// Reads `stock.json` of the project folder when it gets it, and writes a report.
#[cfg(unix)]
const STOCK: &str = r#"import json, os, sys
# Settings are never read from .env.local, stock.py opens neither inputs.jsonl nor more.jsonl.
stock = json.load(open("stock.json")) if os.path.exists("stock.json") else {}
print(stock.get(sys.argv[1], 0))
open("report.txt", "w").write("done\n")
"#;

#[cfg(unix)]
const STOCK_PORT: &str = r#"from json import loads
from pathlib import Path
from sys import argv

data = Path("stock.json")
items = loads(data.read_text()) if data.is_file() else {}
print(items.get(argv[1], 0))
Path("report.txt").write_text("done\n")
"#;

#[cfg(unix)]
#[test]
fn a_file_that_git_ignores_or_that_may_hold_a_secret_is_not_named() {
    let project = Project::new();
    let named = [
        "local.json",
        "prod.env",
        "passwords.json",
        "db_passwd.txt",
        "token.json",
        "apikey.txt",
        "x.netrc",
        "a.npmrc",
        "my.pypirc",
        "stock.json",
    ];
    for name in named {
        project.write(name, "x");
    }
    project.write(
        "src/old.py",
        &format!("# {}\nimport sys\nprint(sys.argv[1])\n", named.join(" ")),
    );
    project.write("port/new.py", "from sys import argv\nprint(argv[1])\n");
    project.write(".gitignore", "local.json\n");
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(project.folder.path())
        .status()
        .unwrap();
    assert!(git.success());
    let answer = project.start(&[], 0);
    let warning = answer["warnings"][0].as_str().unwrap();
    assert!(warning.contains("do not get stock.json,"), "{warning}");
}

#[cfg(unix)]
#[test]
fn a_file_that_the_old_program_names_and_does_not_get_is_said_until_it_is_shared() {
    let project = Project::new();
    fs::remove_dir_all(project.path("src")).unwrap();
    project.write("src/stock.py", STOCK);
    // Not a copy of the old program, which the final check refuses.
    project.write("port/stock.py", STOCK_PORT);
    project.write("stock.json", "{\"apple\": 7}");
    project.write("notes.txt", "nothing names this");
    // Only written by the program; this one is left from running it by hand.
    project.write("report.txt", "old");
    project.write(".env.local", "KEY=1");
    project.write("inputs.jsonl", "{\"args\":[\"apple\"]}\n");

    let answer = project.ata(
        &[
            "start",
            "--old",
            "python3 src/stock.py",
            "--new",
            "python3 port/stock.py",
            "--inputs",
            "inputs.jsonl",
        ],
        0,
    );
    let warnings = answer["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{answer}");
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains("do not get stock.json,"), "{warning}");
    for other in ["notes.txt", "report.txt", ".env", "inputs.jsonl"] {
        assert!(!warning.contains(other), "{warning}");
    }

    project.write("more.jsonl", "{\"args\":[\"pear\"]}\n");
    project.ata(&["add", "more.jsonl"], 0);
    let line = project.ata(&[], 0)["not_shared"].clone();
    assert!(!line.as_str().unwrap().contains("more.jsonl"), "{line}");

    // The line stays, also when the check is done and the answer is kept.
    for _ in 0..2 {
        let gate = project.ata(&["--final"], 0);
        assert_eq!(gate["end_state"], "done", "{gate}");
        assert!(gate["not_shared"].as_str().unwrap().contains("stock.json"));
    }
    let status = project.ata(&[], 0);
    assert_eq!(status["state"], "done", "{status}");
    assert_eq!(status.get("next"), None, "{status}");
    let line = status["not_shared"].as_str().unwrap();
    assert!(line.contains("stock.json"), "{line}");
    for args in [&[][..], &["--final"]] {
        let output = project.command(args).output().unwrap();
        let shown = String::from_utf8(output.stdout).unwrap();
        assert!(shown.contains(line), "{shown}");
    }

    // The printed command, as a shell reads it.
    let (_, printed) = warning.split_once("run: ").unwrap();
    project.set_mode(DecisionMode::Skip);
    let ata = ata_testkit::ata_bin();
    let path = std::env::join_paths(
        std::iter::once(ata.parent().unwrap().to_owned())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut shell = Command::new("sh");
    shell
        .args(["-c", &format!("{printed} --json")])
        .current_dir(project.folder.path())
        .env("PATH", path)
        .env("ATA_AUTHORITY_DIR", project.config.path().join("authority"));
    let answer = json_of(&mut shell, 0);
    assert_eq!(answer["warnings"], json!([]), "{answer}");
    assert_eq!(answer["folders"]["shared"], json!(["stock.json"]));

    assert_eq!(project.ata(&["--final"], 0).get("not_shared"), None);
    assert_eq!(project.ata(&[], 0).get("not_shared"), None);
    // The data is used: a program that does not read it differs.
    project.write(
        "port/stock.py",
        "print(0)\nopen(\"report.txt\", \"w\").write(\"done\\n\")\n",
    );
    project.ata(&["--final"], 1);
}
