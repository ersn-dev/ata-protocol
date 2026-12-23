//! `ata diff OLD NEW` on a small command-line program and wrong copies of it, without a session.

use std::{
    fs,
    io::Write as _,
    process::{Command, Output, Stdio},
};

use ata_types::json::{
    parse_strict,
    serde_json::{Value, json},
};
use tempfile::TempDir;

/// Sums the numbers given as arguments and on stdin.
const OLD: &str = r#"import os, sys
words = sys.argv[1:] + sys.stdin.read().split()
if not words:
    sys.stderr.write("usage: total NUMBER...\n")
    sys.exit(2)
print(os.environ.get("LABEL", "total"), sum(float(word) for word in words))
"#;

/// The same behavior, written differently.
const RIGHT: &str = r#"from os import environ
from sys import argv, exit, stderr, stdin

def main(words):
    if len(words) == 0:
        print("usage: total NUMBER...", file=stderr)
        return 2
    total = 0.0
    for word in words:
        total += float(word)
    print(f"{environ.get('LABEL', 'total')} {total}")
    return 0

exit(main([*argv[1:], *stdin.read().split()]))
"#;

struct Fixture(TempDir);

impl Fixture {
    fn new(new: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("old.py"), OLD).unwrap();
        fs::write(root.path().join("new.py"), new).unwrap();
        fs::create_dir(root.path().join("samples")).unwrap();
        Self(root)
    }

    fn sample(self, name: &str, content: &str) -> Self {
        fs::write(self.0.path().join("samples").join(name), content).unwrap();
        self
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ata_testkit::ata_bin());
        command
            .current_dir(self.0.path())
            .args(["diff", "python3 old.py", "python3 new.py"])
            .args(args);
        command
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn json(&self, args: &[&str], stdin: &str, exit: i32) -> Value {
        let output = self.run(&[args, &["--json"]].concat(), stdin);
        assert_eq!(output.status.code(), Some(exit), "{output:?}");
        parse_strict(&String::from_utf8(output.stdout).unwrap()).unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

const INPUTS: &str = concat!(
    r#"{"args":["1","2.5"]}"#,
    "\n",
    r#"{"args":[]}"#,
    "\n",
    r#"{"args":["1"],"stdin":"2 3","env":{"LABEL":"sum"}}"#,
    "\n",
);

#[test]
fn a_correct_copy_shows_no_difference_and_says_what_was_compared() {
    let fixture = Fixture::new(RIGHT)
        .sample("a.txt", "4 5")
        .sample("b.txt", "6");
    let output = fixture.run(&["--samples", "samples", "--inputs", "-"], INPUTS);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.starts_with("Compared 5 inputs: 5 the same\n"),
        "{shown}"
    );
    assert!(shown.contains("Only these inputs were compared"), "{shown}");
    assert!(shown.contains("\nNext: "), "{shown}");
    // It needs no session and leaves none behind.
    assert!(!fixture.0.path().join(".ata").exists());
}

#[test]
fn a_wrong_copy_is_reported_once_per_mistake_with_the_smallest_input() {
    // Drops ".0" from whole numbers and fails differently without input.
    let wrong = RIGHT
        .replace("{total}\")", "{total:g}\")")
        .replace("return 2", "return 1");
    let fixture = Fixture::new(&wrong)
        .sample("long.txt", "10 20 30")
        .sample("short.txt", "7");
    let args = ["--samples", "samples", "--inputs", "-"];
    let output = fixture.run(&args, INPUTS);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.starts_with("Compared 5 inputs: 1 the same, 4 different\n"),
        "{shown}"
    );
    for expected in [
        "1. 3 inputs differ in stdout\n  smallest input: sample short.txt\n  stdout, line 1:\n    old: total 7.0\n    new: total 7\n",
        "2. 1 input differs in exit code\n  smallest input: {\"args\":[]}\n  exit code: old 2, new 1\n",
        "Next: fix the new program, then run the same command again\n",
    ] {
        assert!(
            shown.contains(expected),
            "{expected:?} missing in:\n{shown}"
        );
    }

    let report = fixture.json(&args, INPUTS, 1);
    assert_eq!(report["inputs"], 5);
    assert_eq!(report["same"], 1);
    assert_eq!(report["different"], 4);
    assert_eq!(report["groups"][0]["count"], 3);
    assert_eq!(
        report["groups"][0]["inputs"],
        json!([
            {"sample": "long.txt"},
            {"sample": "short.txt"},
            {"input": {"args": ["1"], "env": {"LABEL": "sum"}, "stdin": "2 3"}},
        ])
    );
    let example = &report["groups"][0]["example"];
    assert_eq!(example["sample"], "short.txt");
    assert_eq!(
        example["old"],
        json!({"exit": 0, "stdout": "total 7.0\n", "stderr": ""})
    );
    // The example can be given back as an input and shows the same difference.
    let line = example["input"].to_string();
    let again = fixture.json(&["--inputs", "-"], &line, 1);
    assert_eq!(again["groups"][0]["example"]["new"], example["new"]);
}

#[test]
fn missing_or_broken_inputs_and_programs_exit_with_2() {
    let fixture = Fixture::new(RIGHT);
    let broken = "{\"args\":[]}\n{\"args\":\"x\"}\n";
    for (args, stdin, expected) in [
        (&[][..], "", "--samples"),
        (&["--samples", "samples"], "", "no sample files"),
        (&["--samples", "nowhere"], "", "nowhere"),
        (&["--inputs", "-"], "", "the inputs are empty"),
        (&["--inputs", "-"], broken, "inputs line 2: args must be"),
        (&["--inputs", "nowhere.jsonl"], "", "nowhere.jsonl"),
    ] {
        let output = fixture.run(args, stdin);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert!(
            text(&output.stderr).contains(expected),
            "{args:?}: {output:?}"
        );
    }
    let output = Command::new(ata_testkit::ata_bin())
        .current_dir(fixture.0.path())
        .args(["diff", "python3 old.py", "./new.exe", "--samples", "."])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(text(&output.stderr).contains("new program: "), "{output:?}");
}

#[test]
fn a_run_without_a_result_is_not_a_match() {
    let hangs = RIGHT.replace(
        "    total = 0.0\n",
        "    total = 0.0\n    if words == ['9']:\n        import time; time.sleep(60)\n",
    );
    let fixture = Fixture::new(&hangs);
    let args = ["--inputs", "-", "--timeout-seconds", "2"];
    let report = fixture.json(&args, "{\"args\":[\"1\"]}\n{\"args\":[\"9\"]}\n", 2);
    assert_eq!(report["same"], 1);
    assert_eq!(report["different"], 0);
    assert_eq!(report["not_checked"][0]["input"], json!({"args": ["9"]}));
    assert_eq!(
        report["not_checked"][0]["reason"],
        "the new program did not finish within 2 s"
    );
}

#[test]
fn programs_that_always_fail_are_pointed_out() {
    let fixture = Fixture::new(RIGHT);
    fs::write(fixture.0.path().join("old.py"), "import sys\nsys.exit(1)\n").unwrap();
    fs::write(fixture.0.path().join("new.py"), "import sys\nsys.exit(1)\n").unwrap();
    let output = fixture.run(&["--inputs", "-"], INPUTS);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.starts_with("Compared 3 inputs: 3 the same, but both programs failed every time\n")
            && shown.contains("Note: Both programs failed on every input, in the same way.\n")
            && shown
                .ends_with("Next: check the commands and the inputs, or add an input that works\n"),
        "{shown}"
    );

    fs::write(fixture.0.path().join("new.py"), RIGHT).unwrap();
    let output = fixture.run(&["--inputs", "-"], INPUTS);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.contains("Note: The old program failed on every input."),
        "{shown}"
    );
}
