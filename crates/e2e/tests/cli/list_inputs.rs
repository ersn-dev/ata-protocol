//! `ata inputs`, removing a generator, and what daily commands on the agent channel hide.

use std::{fs, path::PathBuf, process::Command};

use ata_testkit::{INC_PROGRAM, ata_bin, fake_project, install_test_tool};
use ata_types::{
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
};
use tempfile::TempDir;

use super::{
    session_diff::{Hiding, body},
    start::{Project, RIGHT, START},
};

fn id_of(line: &str) -> String {
    let body = parse_strict(line.trim()).unwrap();
    Scenario::from_body(body).unwrap().scenario_id
}

/// The only unit of an answer of `ata inputs`.
fn main_of(answer: &Value) -> &Value {
    let units = answer["units"].as_array().unwrap();
    assert_eq!(units.len(), 1, "{answer}");
    assert_eq!(units[0]["unit"], "main");
    &units[0]
}

#[test]
fn inputs_are_listed_with_full_ids_and_marks() {
    let project = Project::new();
    project.start(&[], 0);
    let two_steps = {
        let mut two = parse_strict(body("6", "").trim()).unwrap();
        let step = two["steps"][0].clone();
        two["steps"].as_array_mut().unwrap().push(step);
        two
    };
    project.add(&format!("{two_steps}\n"));

    let answer = project.ata(&["inputs"], 0);
    assert_eq!(answer, project.ata(&["inputs", "main"], 0));
    let main = main_of(&answer);
    assert_eq!(main["withheld"], false);
    let inputs = main["inputs"].as_array().unwrap();
    let shown: Vec<_> = inputs.iter().map(|input| &input["input"]).collect();
    assert_eq!(
        shown[..3],
        [
            &json!({"args": ["2"]}),
            &json!({"args": [{"vary": "5"}]}),
            &json!({"args": ["-1"]}),
        ]
    );
    assert_eq!(inputs[3]["body"], two_steps);
    assert_eq!(inputs[3].get("input"), None);
    let two_steps = canonical_json(&two_steps).unwrap();
    assert_eq!(inputs[3]["scenario_id"], id_of(&two_steps));

    let text = project.shown(&["inputs"]);
    assert!(text.contains("main: 4 recorded inputs\n"), "{text}");
    for (input, line) in inputs.iter().zip([
        "{\"args\":[\"2\"]}",
        "{\"args\":[{\"vary\":\"5\"}]}",
        "{\"args\":[\"-1\"]}",
    ]) {
        let line = format!("  {}  {line}\n", input["scenario_id"].as_str().unwrap());
        assert!(text.contains(&line), "{line} in {text}");
    }

    // The id is the one that a removal takes.
    let id = inputs[0]["scenario_id"].as_str().unwrap();
    let removal = project.ata(&["remove-inputs", "main", id, "--reason", "not wanted"], 0);
    assert_eq!(removal["proposal"]["scenario_ids"], json!([id]));
    project.decide(removal["proposal"]["id"].as_str().unwrap(), true);
    let left = project.ata(&["inputs"], 0);
    assert_eq!(
        main_of(&left)["inputs"].as_array().unwrap()[..],
        inputs[1..]
    );

    let other = project.message(&["inputs", "other"]);
    assert!(other.contains("only main"), "{other}");
}

#[test]
fn a_long_input_is_cut_in_text_only() {
    let project = Project::new();
    project.start(&[], 0);
    let long = "x".repeat(5000);
    project.add(&format!("{{\"args\":[\"2\"],\"stdin\":\"{long}\"}}\n"));
    let answer = project.ata(&["inputs"], 0);
    assert_eq!(main_of(&answer)["inputs"][3]["input"]["stdin"], json!(long));
    let text = project.shown(&["inputs"]);
    assert!(!text.contains(&long), "{text}");
    assert!(text.contains("--json"), "{text}");
}

#[test]
fn a_sample_is_named_beside_the_input_it_gave() {
    let project = Project::new();
    let program = "import sys\nprint(sum(map(int, sys.stdin.read().split())))\n";
    project.write("src/old.py", program);
    project.write("samples/a.txt", "4 5");
    project.ata(&[&START[..7], &["--samples", "samples"]].concat(), 0);
    let answer = project.ata(&["inputs"], 0);
    assert_eq!(main_of(&answer)["inputs"][0]["input"]["args"], json!([]));
    let text = project.shown(&["inputs"]);
    assert!(text.contains("4 5"), "{text}");
}

#[test]
fn without_a_migration_inputs_names_the_first_command() {
    let project = Project::new();
    let message = project.message(&["inputs"]);
    assert!(message.contains("ata start --old"), "{message}");
}

#[test]
fn a_saved_generator_can_be_removed() {
    let project = Project::new();
    project.start(&[], 0);
    project.write(
        "gen.py",
        "import json, sys\nfor n in range(int(sys.argv[-1])):\n    print(json.dumps({'args': [str(n)]}))\n",
    );
    let remove = |command: &'static str| ["add", command, "--as", "generator", "--remove"];
    let none = project.message(&remove("python3 gen.py"));
    assert!(none.contains("no generator is saved"), "{none}");

    for command in ["python3 gen.py", "python3 -B gen.py"] {
        project.ata(&["add", command, "--as", "generator"], 0);
    }
    let before = project.read(".ata/work/diff.json");
    let unknown = project.message(&remove("python3 other.py"));
    for word in ["python3 other.py", "python3 gen.py", "python3 -B gen.py"] {
        assert!(unknown.contains(word), "{unknown}");
    }
    assert_eq!(project.read(".ata/work/diff.json"), before);

    // It need not exist any more.
    fs::remove_file(project.path("gen.py")).unwrap();
    let removed = project.ata(&remove("python3 gen.py"), 0);
    assert_eq!(
        (&removed["as"], &removed["removed"], &removed["next"]),
        (&json!("generator"), &json!(true), &json!("ata diff"))
    );
    let text = project.shown(&remove("python3 -B gen.py"));
    assert!(
        text.starts_with("Removed the generator for main."),
        "{text}"
    );
    assert_eq!(project.ata(&["diff"], 0)["generated"], 0);
}

#[test]
fn no_daily_command_shows_a_hidden_or_an_unused_secret_input() {
    let hiding = Hiding::new();
    let project = &hiding.project;
    let work = || {
        let work = fs::read_dir(project.path(".ata/work")).unwrap();
        let files = work.map(|file| fs::read_to_string(file.unwrap().path()).unwrap());
        files.collect::<String>()
    };
    let both = |args: &[&str]| {
        let json = project.shown(&[args, &["--json"]].concat());
        [project.shown(args), json]
    };

    // Nothing is drawn: no input, and no number of them.
    let secrets = hiding.undrawn();
    let withheld = project.ata(&["inputs"], 0);
    assert_eq!(
        withheld,
        json!({"units": [{"unit": "main", "withheld": true, "inputs": []}]})
    );
    let text = project.shown(&["inputs"]);
    assert!(text.contains("ata --final"), "{text}");
    assert!(!text.contains(|one: char| one.is_ascii_digit()), "{text}");
    for args in [
        &["inputs"][..],
        &["diff"],
        &["start"],
        &["start", "--again"],
    ] {
        secrets.assert_absent(&both(args));
    }
    secrets.assert_absent(&[work()]);

    let secrets = hiding.draw();
    let listed = project.ata(&["inputs"], 0);
    let listed = main_of(&listed)["inputs"].as_array().unwrap();
    assert_eq!(listed.len(), secrets.visible.len());
    for input in listed {
        assert!(
            secrets
                .visible
                .contains(input["scenario_id"].as_str().unwrap())
        );
    }
    project.write("more.jsonl", "{\"args\":[\"8\"]}\n");
    let commands = [
        &["inputs"][..],
        &["start"],
        &["start", "--again"],
        &["add", "more.jsonl"],
        &["diff", "--extra", "0"],
    ];
    let old = project.read("src/old.py");
    let wrong = RIGHT.replace("* value", "* value + 1");
    for (old, new) in [
        (old.clone(), RIGHT.to_owned()),
        (old.clone(), wrong),
        // Another result for every input, and then no output at all.
        (old.replace("* rate()", "* rate() + 1"), RIGHT.to_owned()),
        (
            format!("import sys\nsys.exit(sys.argv)\n{old}"),
            RIGHT.to_owned(),
        ),
        // Another one each time, which the user is told by naming the inputs.
        (
            format!("import time\nprint(time.time_ns())\n{old}"),
            RIGHT.to_owned(),
        ),
    ] {
        project.write("src/old.py", &old);
        project.write("port/new.py", &new);
        for args in &commands {
            secrets.assert_absent(&both(args));
        }
        secrets.assert_absent(&[work()]);
    }
}

const POOL: [i64; 3] = [700_001, 700_002, 700_003];

/// A recorded and checked migration with a manifest that hides one input of [`POOL`]. Its driver
/// refuses every run, and quotes the input, while the file `broken` exists.
struct HidingTool {
    project: TempDir,
    config: TempDir,
}

impl HidingTool {
    fn unrecorded() -> Self {
        let migration = Self {
            project: fake_project(INC_PROGRAM),
            config: tempfile::tempdir().unwrap(),
        };
        let tool = install_test_tool(migration.tool(), &POOL, &["result"]);
        let driver = fs::read_to_string(tool.join("driver.py")).unwrap();
        let refuse = format!(
            r#"import json as _json
_handle = Driver.handle
def _refuse(self, line):
    if b'"execute"' in line and os.path.exists({:?}):
        return _error_text(_json.loads(line)["id"], -32000, "cannot run " + line.decode())
    return _handle(self, line)
Driver.handle = _refuse


if __name__ == "__main__":"#,
            migration.broken()
        );
        let driver = driver.replace("if __name__ == \"__main__\":", &refuse);
        fs::write(tool.join("driver.py"), driver).unwrap();
        let path = tool.join("ata-manifest.json");
        let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
        manifest["targets"]["target"]["policy"] =
            json!({"hidden_count": 1, "sealed": {"batch_size": 0}});
        fs::write(&path, canonical_json(&manifest).unwrap()).unwrap();
        fs::create_dir(migration.project.path().join("migrated")).unwrap();
        migration.write("migrated/subject.py", INC_PROGRAM);
        migration
    }

    fn checked() -> Self {
        let migration = Self::unrecorded();
        migration.run(&Self::START, 0);
        migration.run(&["--final"], 0);
        migration
    }

    const START: [&str; 5] = [
        "start",
        "--manifest",
        "inc-fixture",
        "--workspace",
        "migrated",
    ];

    fn tool(&self) -> PathBuf {
        self.config.path().join("inc-fixture")
    }

    fn broken(&self) -> PathBuf {
        self.config.path().join("broken")
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.project.path().join(path), text).unwrap();
    }

    fn run(&self, args: &[&str], exit: i32) -> String {
        let output = Command::new(ata_bin())
            .current_dir(self.project.path())
            .env("ATA_MANIFEST_PATH", self.tool())
            .env("ATA_AUTHORITY_DIR", self.config.path().join("authority"))
            .args(args)
            .output()
            .unwrap();
        let text =
            String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(exit), "{args:?}: {text}");
        text
    }

    /// `ata start --again` has to fail with `expected` and to name no recorded input.
    fn again_fails_without_inputs(&self, expected: &str) {
        for args in [&["start", "--again"][..], &["start", "--again", "--json"]] {
            let failed = self.run(args, 2);
            assert!(failed.contains(expected), "{failed}");
            assert!(!failed.contains("sha256:"), "{failed}");
            for input in POOL {
                assert!(!failed.contains(&input.to_string()), "{failed}");
            }
        }
    }
}

/// The kernel names the inputs of an unstable run for the user, and counts them for an agent.
#[test]
fn unstable_results_of_recorded_inputs_are_only_counted() {
    let migration = HidingTool::checked();
    let unstable = "import time\ndef inc(n):\n    return time.time_ns()\n";
    migration.write("src/subject.py", unstable);
    migration.again_fails_without_inputs("different results for 3 recorded inputs");
}

/// A tool can put the input that it runs into its error.
#[test]
fn the_words_of_a_tool_that_fails_on_recorded_inputs_are_left_out() {
    let migration = HidingTool::checked();
    fs::write(migration.broken(), "").unwrap();
    migration.again_fails_without_inputs("ata inputs");
}

#[test]
fn the_reasons_of_a_failed_check_are_those_for_an_agent() {
    let migration = HidingTool::checked();
    // Wrong for every input, so the hidden one fails as well.
    let wrong = INC_PROGRAM.replace("n + 1", "n + 2");
    migration.write("migrated/subject.py", &wrong);
    migration.run(&["--final"], 1);
    let after = migration.run(&["start", "--json"], 0);
    assert!(after.contains("hidden verification failed"), "{after}");
    assert!(!after.contains("hidden arm"), "{after}");
}

#[test]
fn a_tool_that_fails_on_new_inputs_is_quoted() {
    let migration = HidingTool::unrecorded();
    let quoted = "RPC error -32000: cannot run";
    // Nothing is recorded, so nothing is hidden.
    fs::write(migration.broken(), "").unwrap();
    let first = migration.run(&HidingTool::START, 2);
    assert!(first.contains(quoted), "{first}");
    fs::remove_file(migration.broken()).unwrap();
    migration.run(&["start"], 0);
    migration.run(&["--final"], 0);

    fs::write(migration.broken(), "").unwrap();
    let line = json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [900_009]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}},
    });
    migration.write("more.jsonl", &format!("{line}\n"));
    let added = migration.run(&["add", "more.jsonl"], 2);
    assert!(added.contains(quoted), "{added}");
}
