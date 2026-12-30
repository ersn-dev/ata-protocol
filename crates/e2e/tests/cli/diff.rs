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
    let args = ["--samples", "samples", "--inputs", "-", "--extra", "0"];
    let output = fixture.run(&args, INPUTS);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.starts_with("Compared 5 inputs: 5 the same\n"),
        "{shown}"
    );
    assert!(shown.contains("Only these inputs were compared"), "{shown}");
    assert!(shown.contains("\nNext: "), "{shown}");
    assert!(shown.contains("run it again with --extra 300"), "{shown}");
    // It needs no session and leaves none behind.
    assert!(!fixture.0.path().join(".ata").exists());
}

#[test]
fn a_reader_that_stops_early_changes_nothing() {
    let fixture = Fixture::new(OLD).sample("a.txt", "1");
    let args = ["--samples", "samples", "--extra", "0", "--json"];
    for args in [&args[..4], &args] {
        let mut command = fixture.command(args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        drop(child.stdout.take());
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
        assert_eq!(text(&output.stderr), "");
    }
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
    let args = ["--samples", "samples", "--inputs", "-", "--extra", "0"];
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
    let again = fixture.json(&["--inputs", "-", "--extra", "0"], &line, 1);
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
fn a_new_program_that_hangs_is_different() {
    let hangs = RIGHT.replace(
        "    total = 0.0\n",
        "    total = 0.0\n    if words == ['9']:\n        import time; time.sleep(60)\n",
    );
    let fixture = Fixture::new(&hangs);
    let args = ["--inputs", "-", "--timeout-seconds", "2", "--extra", "0"];
    let inputs = "{\"args\":[\"1\"]}\n{\"args\":[\"9\"]}\n";
    let report = fixture.json(&args, inputs, 1);
    assert_eq!(
        (&report["same"], &report["different"]),
        (&json!(1), &json!(1))
    );
    let example = &report["groups"][0]["example"];
    assert_eq!(example["input"], json!({"args": ["9"]}));
    assert_eq!(example["new"]["exit"], json!({"timed_out_seconds": 2}));
    let shown = text(&fixture.run(&args, inputs).stdout);
    assert!(shown.contains("new still running after 2 s"), "{shown}");
}

#[test]
fn an_input_the_old_program_cannot_finish_is_not_a_match() {
    let fixture = Fixture::new(RIGHT);
    fs::write(
        fixture.0.path().join("old.py"),
        "import time; time.sleep(60)\n",
    )
    .unwrap();
    let args = ["--inputs", "-", "--timeout-seconds", "1"];
    let report = fixture.json(&args, "{\"args\":[\"9\"]}\n", 2);
    assert_eq!(
        (&report["same"], &report["different"]),
        (&json!(0), &json!(0))
    );
    assert_eq!(
        report["not_checked"][0]["reason"],
        "the old program did not finish within 1 s"
    );
}

/// Everything in a folder and what the files hold.
fn tree(folder: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, String> {
    let mut tree = std::collections::BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            tree.extend(self::tree(&path));
            tree.insert(path, "folder".into());
        } else {
            tree.insert(path.clone(), fs::read_to_string(&path).unwrap());
        }
    }
    tree
}

#[test]
fn no_run_sees_another_one_and_the_files_are_compared() {
    let fixture = Fixture::new("");
    let folder = fixture.0.path();
    // Moves a file, adds to another and says what it found.
    let old = r#"import os, sys
name = sys.argv[1]
print(os.getcwd(), os.environ['PWD'], sorted(os.listdir()), open('stock').read())
open('stock', 'a').write(name)
os.makedirs('out')
os.rename('data.txt', 'out/' + name)
open(os.path.join(os.getcwd(), 'log'), 'w').write(str(os.getpid()))
"#;
    fs::write(folder.join("old.py"), old).unwrap();
    fs::write(folder.join("new.py"), old).unwrap();
    fs::write(folder.join("stock"), "1").unwrap();
    fs::write(folder.join("data.txt"), "a\nb\n").unwrap();
    let before = tree(folder);
    let inputs: String = (0..12)
        .map(|n| format!("{{\"args\":[\"f{n}\"]}}\n"))
        .collect();
    let args = ["--inputs", "-", "--ignore-file", "log", "--extra", "0"];
    let report = fixture.json(&args, &inputs, 0);
    assert_eq!(report["same"], 12, "{report}");
    // Without it the log differs, and it says where the programs ran.
    let report = fixture.json(&["--inputs", "-", "--extra", "0"], &inputs, 1);
    assert_eq!(report["groups"][0]["differs"], json!(["files"]));
    let output = &report["groups"][0]["example"]["old"];
    let real = folder.canonicalize().unwrap();
    let start = format!("{0} {0} ['data.txt', ", real.display());
    let stdout = output["stdout"].as_str().unwrap();
    assert!(
        stdout.starts_with(&start) && stdout.ends_with(" 1\n"),
        "{stdout}"
    );
    assert_eq!(output["files"]["data.txt"], "removed");
    assert_eq!(output["files"]["out/f0"], json!({"added": "a\nb\n"}));
    assert_eq!(output["files"]["stock"], json!({"modified": "1f0"}));

    let new = old.replace("'a').write(name)", "'a').write(name + '!')");
    fs::write(folder.join("new.py"), &new).unwrap();
    let shown = text(&fixture.run(&args, "{\"args\":[\"x\"]}\n").stdout);
    let expected = "1. 1 input differs in files\n  smallest input: {\"args\":[\"x\"]}\n  files changed:\n    old: D data.txt, A out/, A out/x, M stock\n    new: D data.txt, A out/, A out/x, M stock\n  file stock, line 1:\n    old: 1x\n    new: 1x!\n";
    assert!(shown.contains(expected), "{shown}");
    let new = old.replace("os.rename('data.txt', 'out/' + name)", "");
    fs::write(folder.join("new.py"), &new).unwrap();
    let shown = text(&fixture.run(&args, "{\"args\":[\"x\"]}\n").stdout);
    let expected = "  file data.txt:\n    old: removed\n    new: not changed\n";
    assert!(shown.contains(expected), "{shown}");

    fs::write(folder.join("new.py"), old).unwrap();
    assert_eq!(tree(folder), before);
}

#[test]
fn a_file_can_be_read_with_a_command() {
    let fixture = Fixture::new("");
    let folder = fixture.0.path();
    let write = |name: &str, text: &str| fs::write(folder.join(name), text).unwrap();
    // The same rows; the new one leaves other bytes, and writes a wrong row for 7.
    let program = r#"import json, sqlite3, sys
db = sqlite3.connect('stock.db')
db.execute('insert into item values (?)', (sys.argv[1],))
db.commit()
"#;
    write(
        "old.py",
        &format!("{program}json.dump({{'a': 1, 'b': 2}}, open('out.json', 'w'))\n"),
    );
    let new = program.replace("(sys.argv[1],)", "(sys.argv[1].replace('7', '8'),)");
    write(
        "new.py",
        &format!(
            "{new}db.execute('pragma user_version = 5')\njson.dump({{'b': 2, 'a': 1}}, open('out.json', 'w'), indent=1)\n"
        ),
    );
    // Leaves a file, as some of these commands do.
    write(
        "show.py",
        "import sqlite3, sys\nopen('left', 'w')\nprint(*sqlite3.connect(sys.argv[1]).iterdump(), sep='\\n')\n",
    );
    let made = Command::new("python3")
        .current_dir(folder)
        .args([
            "-c",
            "import sqlite3; sqlite3.connect('stock.db').execute('create table item (name)')",
        ])
        .status()
        .unwrap();
    assert!(made.success());
    let before = fs::read(folder.join("stock.db")).unwrap();

    let input = "{\"args\":[\"1\"]}\n{\"args\":[\"2\"]}\n";
    let report = fixture.json(&["--inputs", "-", "--extra", "0"], input, 1);
    let notes = report["notes"].to_string();
    assert!(notes.contains("=jq -S . {}"), "{notes}");
    let args = [
        "--inputs",
        "-",
        "--extra",
        "0",
        "--read-with",
        "*.json=python3 -m json.tool --sort-keys",
    ];
    let notes = fixture.json(&args, input, 1)["notes"].to_string();
    assert!(
        notes.contains("--read-with \\\"stock.db=sqlite3 {} .dump"),
        "{notes}"
    );

    let args = [&args[..], &["--read-with", "stock.db=python3 show.py {}"]].concat();
    let report = fixture.json(&args, input, 0);
    assert_eq!(report["same"], 2, "{report}");
    let shown = text(&fixture.run(&args, "{\"args\":[\"7\"]}\n").stdout);
    for expected in [
        "file stock.db, line 3:\n",
        "old: INSERT INTO \"item\" VALUES('7');\n",
        "new: INSERT INTO \"item\" VALUES('8');\n",
    ] {
        assert!(shown.contains(expected), "{expected}: {shown}");
    }
    assert!(!shown.contains("A left"), "{shown}");
    assert_eq!(fs::read(folder.join("stock.db")).unwrap(), before);
    assert!(!folder.join("left").exists());

    // Other bytes that show the same as before are no change, and a failure is no match.
    write("old.py", "pass\n");
    write(
        "new.py",
        "import sqlite3\nsqlite3.connect('stock.db').execute('pragma user_version = 5')\n",
    );
    fixture.json(&args, input, 0);
    write("new.py", "open('stock.db', 'w').write('broken')\n");
    let report = fixture.json(&args, input, 2);
    let reason = report["not_checked"][0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("--read-with of stock.db: the command failed"),
        "{reason}"
    );
    let args = [
        "--inputs",
        "-",
        "--extra",
        "0",
        "--read-with",
        "stok.db=python3 show.py",
    ];
    write("new.py", "pass\n");
    let notes = fixture.json(&args, input, 0)["notes"].to_string();
    assert!(
        notes.contains("--read-with stok.db was not used"),
        "{notes}"
    );
}

#[test]
fn a_database_that_was_not_closed_is_read_as_well() {
    let fixture = Fixture::new("");
    let folder = fixture.0.path();
    let write = |name: &str, text: &str| fs::write(folder.join(name), text).unwrap();
    write(
        "show.py",
        "import sqlite3, sys\nprint(*sqlite3.connect(sys.argv[1]).iterdump(), sep='\\n')\n",
    );
    let made = Command::new("python3")
        .current_dir(folder)
        .args(["-c", "import sqlite3; db = sqlite3.connect('stock.db'); db.execute('pragma journal_mode = wal'); db.execute('create table item (name)')"])
        .status()
        .unwrap();
    assert!(made.success());
    // The rows stay in stock.db-wal.
    let program = "import os, sqlite3, sys\ndb = sqlite3.connect('stock.db')\ndb.execute('insert into item values (?)', (sys.argv[1],))\ndb.commit()\nos._exit(0)\n";
    write("old.py", program);
    write(
        "new.py",
        &program.replace("(sys.argv[1],)", "(sys.argv[1].replace('7', '8'),)"),
    );
    let args = [
        "--inputs",
        "-",
        "--extra",
        "0",
        "--read-with",
        "stock.db=python3 show.py",
    ];
    let report = fixture.json(&args, "{\"args\":[\"1\"]}\n{\"args\":[\"7\"]}\n", 1);
    assert_eq!(report["same"], 1, "{report}");
    let example = &report["groups"][0]["example"];
    assert_eq!(example["input"], json!({"args": ["7"]}));
    let files = example["old"]["files"].as_object().unwrap();
    assert_eq!(files.keys().collect::<Vec<_>>(), ["stock.db"]);
    assert!(!folder.join("stock.db-wal").exists());
    // More than is kept, and the answer says what helps.
    write(
        "much.py",
        "import sys\nprint('x' * (5 << 20), len(open(sys.argv[1] + '-wal', 'rb').read()), sys.argv[1])\nprint(open(sys.argv[1] + '-wal', 'rb').read())\n",
    );
    let much = [
        "--inputs",
        "-",
        "--extra",
        "0",
        "--read-with",
        "stock.db=python3 much.py",
    ];
    let notes = fixture.json(&much, "{\"args\":[\"7\"]}\n", 1)["notes"].to_string();
    assert!(notes.contains("Let it show less"), "{notes}");
    // One that is left out stays so.
    let ignored = [&args[..], &["--ignore-file", "stock.db"]].concat();
    fixture.json(&ignored, "{\"args\":[\"7\"]}\n", 0);
    // Who removes the files beside it loses rows, although stock.db stays as it is.
    let done = Command::new("python3")
        .current_dir(folder)
        .args(["old.py", "77"])
        .status();
    assert!(done.unwrap().success() && folder.join("stock.db-wal").exists());
    let removes = "import os\nos.remove('stock.db-wal')\nos.remove('stock.db-shm')\n";
    let old = fs::read_to_string(folder.join("old.py")).unwrap();
    let new = fs::read_to_string(folder.join("new.py")).unwrap();
    write("old.py", "pass\n");
    write("new.py", removes);
    fixture.json(&args, "{\"args\":[]}\n", 1);
    write("old.py", &old);
    write("new.py", &new);
    // The files beside the database are never suggested to be left out.
    let report = fixture.json(
        &["--inputs", "-", "--extra", "0"],
        "{\"args\":[\"7\"]}\n",
        1,
    );
    let notes = report["notes"].to_string();
    assert!(
        notes.contains("--read-with \\\"stock.db=sqlite3 {} .dump"),
        "{notes}"
    );
    assert!(!notes.contains("--ignore-file"), "{notes}");
}

#[test]
fn what_is_outside_the_project_is_named() {
    let fixture = Fixture::new(RIGHT);
    let inside = fixture.0.path().join("samples");
    let diff = |old: &str| {
        let mut child = Command::new(ata_testkit::ata_bin())
            .current_dir(&inside)
            .args(["diff", old, "python3 -V", "--inputs", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = b"{\"args\":[\"../new.py\",\"../none\",\"..\"]}\n";
        // It may end before it reads this.
        let _ = child.stdin.take().unwrap().write_all(input);
        child.wait_with_output().unwrap()
    };
    let refused = diff("python3 ../old.py");
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    let shown = text(&refused.stderr);
    assert!(
        shown.contains("old program: ../old.py is outside the project folder"),
        "{shown}"
    );
    // Both fail alike only because the file is not there.
    let output = diff("python3 -V");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.contains("because it is outside the project folder: ../new.py. "),
        "{shown}"
    );
}

#[test]
fn a_change_of_the_project_itself_is_named() {
    // It knows the full path of one file and writes another one into its copy.
    let program =
        "import sys\nopen('HERE/log', 'a').write('x')\nopen('own', 'w')\nprint(sys.argv[1])\n";
    let input = "{\"args\":[{\"vary\":\"2\"}]}\n";
    let (shown, names) = files_after(program, input, &["--extra", "5"], &[]);
    assert!(
        shown.contains(
            "changed in the project folder itself while the programs ran in copies of it: log. "
        ),
        "{shown}"
    );
    assert_eq!(names, ["log"]);
    assert!(
        shown.starts_with("Compared 1 input: 0 the same, 1 different\n"),
        "{shown}"
    );

    // Two programs that do the same are not called the same then.
    let fixture = Fixture::new("");
    let log = fixture.0.path().join("log");
    let program = format!("open({log:?}, 'a').write('x')\n");
    fs::write(fixture.0.path().join("old.py"), &program).unwrap();
    fs::write(fixture.0.path().join("new.py"), &program).unwrap();
    let args = ["--inputs", "-", "--extra", "5"];
    let report = fixture.json(&args, input, 2);
    assert_eq!(report["changed_in_project"], json!(["log"]));
    assert_eq!((&report["same"], &report["made"]), (&json!(1), &json!(0)));
    // A file that nobody cares about is no reason.
    let args = [&args[..], &["--ignore-file", "log"]].concat();
    let report = fixture.json(&args, input, 0);
    assert_eq!(report["made"], 5);
    // But a program may have read it.
    let notes = report["notes"].to_string();
    assert!(
        notes.contains("changed in the project folder during the runs: log."),
        "{notes}"
    );

    // Made inputs stop as soon as one of them does it.
    let made = format!("import sys\nif sys.argv[1] != '2': open({log:?}, 'a').write('x')\n");
    fs::write(fixture.0.path().join("old.py"), &made).unwrap();
    fs::write(fixture.0.path().join("new.py"), &made).unwrap();
    let args = ["--inputs", "-", "--extra", "100", "--jobs", "1"];
    assert_eq!(fixture.json(&args, input, 2)["made"], 4);
}

#[test]
fn an_old_program_that_changes_its_answer_is_pointed_out() {
    let fixture = Fixture::new("print(1)\n");
    let changes = "import time\nprint(time.time_ns())\n";
    fs::write(fixture.0.path().join("old.py"), changes).unwrap();
    let args = ["--inputs", "-", "--extra", "1"];
    let report = fixture.json(&args, "{\"args\":[]}\n", 1);
    assert_eq!(report["groups"][0]["stable"], false);
    let next = report["next"].as_str().unwrap();
    assert!(
        next.starts_with("make the old program give the same output"),
        "{next}"
    );
}

#[test]
fn an_exit_code_that_stays_is_a_real_difference() {
    let fixture = Fixture::new("print(1)\n");
    let fails = "import sys, time\nprint(time.time_ns())\nsys.exit(3)\n";
    fs::write(fixture.0.path().join("old.py"), fails).unwrap();
    let args = ["--inputs", "-", "--extra", "1"];
    let report = fixture.json(&args, "{\"args\":[]}\n", 1);
    assert_eq!(report["groups"][0]["stable"], true);
}

#[test]
fn hidden_characters_are_shown_and_can_be_repeated() {
    let fixture = Fixture::new("import sys\nprint(len(sys.argv[1].strip('\\ufeff')))\n");
    let old = "import sys\nprint(len(sys.argv[1]))\n";
    fs::write(fixture.0.path().join("old.py"), old).unwrap();
    let args = ["--inputs", "-", "--extra", "0"];
    let line = r#"{"args":["\ufeff"]}"#;
    let shown = text(&fixture.run(&args, line).stdout);
    assert!(
        shown.contains(&format!("smallest input: {line}\n")),
        "{shown}"
    );
}

/// Runs the same program on both sides, except that the new one prints more. `HERE` in it is the
/// project folder itself. Returns what is new there.
fn files_after(
    program: &str,
    inputs: &str,
    extra: &[&str],
    files: &[&str],
) -> (String, Vec<String>) {
    let fixture = Fixture::new("");
    let folder = fixture.0.path();
    let program = program.replace("HERE", folder.to_str().unwrap());
    fs::write(folder.join("new.py"), format!("{program}print('new')\n")).unwrap();
    fs::write(folder.join("old.py"), program).unwrap();
    for name in files {
        fs::write(folder.join(name), "precious").unwrap();
    }
    let shown = text(
        &fixture
            .run(&[&["--inputs", "-"], extra].concat(), inputs)
            .stdout,
    );
    for name in files {
        let content = fs::read_to_string(folder.join(name)).unwrap_or_default();
        assert_eq!(content, "precious", "{name} after {extra:?}:\n{shown}");
    }
    let names = fs::read_dir(folder).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let known = ["old.py", "new.py", "samples"];
    let mut names: Vec<_> = names
        .filter(|name| !known.contains(&name.as_str()) && !files.contains(&name.as_str()))
        .collect();
    names.sort();
    (shown, names)
}

#[test]
fn no_file_is_touched_that_no_given_input_names() {
    // Writes to the file after --out, reads the last one.
    let copies = "import sys\nargs = sys.argv[1:]\nopen(args[args.index('--out') + 1], 'w').write('x')\nprint(open(args[-1]).read())\n";
    // Deletes the named files with --delete and without --dry-run.
    let deletes = "import os, sys\nfor name in sys.argv[1:]:\n    if '--delete' in sys.argv and '--dry-run' not in sys.argv and os.path.exists(name): os.remove(name)\nprint(len(sys.argv))\n";
    // Deletes one file unless something prevents it; every given input does.
    let guarded = "import os, sys\nargs = sys.argv[1:]\nsafe = args[:1] == ['preview'] or args[:2] == ['--delete', '0'] or '--dry-run' in args or '--delete=false' in args or os.environ.get('DRY_RUN') == '1'\nif not safe: os.remove('keep.txt')\nprint(sys.stdin.read())\n";
    // Deletes one file unless --dry-run is given.
    let cleans = "import os, sys\nif '--dry-run' not in sys.argv: os.remove('keep.txt')\nprint(sys.stdin.read())\n";
    // Deletes one file unless stdin says not to.
    let asks = "import json, os, sys\nif not json.load(sys.stdin).get('dry_run'): os.remove('keep.txt')\nprint(sys.argv[1])\n";
    for extra in [&["--extra", "0"][..], &["--extra", "150"]] {
        let inputs = r#"{"args":[{"vary":"7"}],"stdin":"{\"dry_run\": true, \"id\": 500}"}"#;
        files_after(asks, inputs, extra, &["keep.txt"]);
        let inputs = "{\"args\":[\"--out\",\"result\",\"data.txt\"]}\n";
        let (_, names) = files_after(copies, inputs, extra, &["data.txt"]);
        assert!(names.is_empty(), "{names:?} after {extra:?}");
        let inputs = "{\"args\":[\"keep.txt\"]}\n{\"args\":[\"--delete\",\"gone.txt\"]}\n";
        files_after(deletes, inputs, extra, &["keep.txt"]);
        let inputs = "{\"args\":[\"--dry-run\"],\"stdin\":{\"vary\":\"a 1\\nb 2\\n\"}}\n";
        files_after(cleans, inputs, extra, &["keep.txt"]);
        for input in [
            r#"{"args":["--delete=false","keep.txt"],"stdin":{"vary":"a 1\n"}}"#,
            r#"{"args":["--dry-run","keep.txt"],"stdin":{"vary":"a 1\n"}}"#,
            r#"{"args":["--verbose"],"stdin":{"vary":"a 1\n"},"env":{"DRY_RUN":"1"}}"#,
            r#"{"args":["preview",{"vary":"7"}],"stdin":{"vary":"a 1\n"}}"#,
            r#"{"args":["preview"],"stdin":{"vary":"a 1\n"}}"#,
            r#"{"args":["--delete","0",{"vary":"7"}],"stdin":{"vary":"a 1\n"}}"#,
        ] {
            let other = r#"{"args":["--clean"],"env":{"DRY_RUN":"1"}}"#;
            files_after(
                guarded,
                &format!("{input}\n{other}\n"),
                extra,
                &["keep.txt"],
            );
        }
    }
}

#[test]
fn plain_differences_are_made_small_before_rare_ones() {
    let fixture = Fixture::new("");
    // More kinds of rare characters differ, and more often, than examples are made small for.
    let new = "import sys\ntext = sys.argv[1]\nfor mark, part in zip('!?%&~/', ['😀', 'é', 'İ', '\\xa0', '\\u0301', '٣']):\n    if part in text: print(mark); break\nelse: print('=' if '0x1' in text else 'ok')\n";
    fs::write(fixture.0.path().join("old.py"), "print('ok')\n").unwrap();
    fs::write(fixture.0.path().join("new.py"), new).unwrap();
    let inputs = "{\"args\":[{\"vary\":\"Abc\"}]}\n{\"args\":[{\"vary\":\"7\"}]}\n";
    let report = fixture.json(&["--inputs", "-", "--extra", "200"], inputs, 1);
    let groups = report["groups"].as_array().unwrap();
    assert!(groups.len() > 5, "{report}");
    let example = &groups[0]["example"]["input"];
    assert_eq!(unmarked(example), json!({"args": ["0x1"]}), "{report}");
}

#[test]
fn only_the_given_inputs_run_unless_more_are_asked_for() {
    let counts = "import sys\nopen(sys.argv[1], 'a').write('x')\nprint(sys.stdin.read())\n";
    let input = "{\"args\":[\"/dev/null\"],\"stdin\":\"a 1\\n\"}\n";
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("runs");
    let input = input.replace("/dev/null", log.to_str().unwrap());
    // The programs differ, and still each runs once when --extra 0 is given.
    files_after(counts, &input, &["--extra", "0"], &[]);
    assert_eq!(fs::read_to_string(&log).unwrap(), "xx");
}

#[test]
fn arguments_change_only_when_one_is_marked() {
    let fixture = Fixture::new(&RIGHT.replace("{total}\")", "{total:.10g}\")"));
    fs::write(
        fixture.0.path().join("old.py"),
        RIGHT.replace("{total}\")", "{total:.12g}\")"),
    )
    .unwrap();
    let args = ["--inputs", "-", "--ignore-stderr", "--extra", "40"];
    // Unmarked CLI arguments auto-vary by default.
    let plain = "{\"args\":[\"7\"]}\n";
    let report = fixture.json(&args, plain, 1);
    assert_eq!(report["made"], 40, "{report}");
    assert_eq!(report["never_changed"], json!([]), "{report}");
    // Explicit {"fixed": ...} locks an argument from varying.
    let locked = "{\"args\":[{\"fixed\":\"7\"}]}\n";
    let report = fixture.json(&args, locked, 0);
    assert_eq!(report["made"], 0, "{report}");
    assert_eq!(
        report["never_changed"],
        json!([{"input": {"args": [{"fixed": "7"}]}}]),
        "{report}"
    );
    let note = report["notes"][1].as_str().unwrap();
    assert!(
        note.starts_with("Never changed, apart from what … stands for: 7. "),
        "{note}"
    );
    let how = "{\"vary\":\"2.5\"}";
    assert!(report["next"].as_str().unwrap().contains(how), "{report}");
    // The same is said before anyone asks for more.
    let report = fixture.json(&args[..3], locked, 0);
    assert!(report["next"].as_str().unwrap().contains(how), "{report}");
    // A stdin marked fixed stays fixed, and a mark in one input does not hide the other.
    let one = "{\"args\":[\"7\"]}\n{\"args\":[],\"stdin\":{\"fixed\":\"1 2\"}}\n";
    let report = fixture.json(&args, one, 1);
    let kept = json!([{"input": {"args": [], "stdin": {"fixed": "1 2"}}}]);
    assert_eq!(report["never_changed"], kept, "{report}");
    let stdin = report["groups"].to_string();
    assert!(!stdin.contains("stdin\":{\"vary"), "{report}");

    // An explicit vary mark still works and the example can be given back with its mark.
    let report = fixture.json(&args, "{\"args\":[{\"vary\":\"7\"}]}\n", 1);
    assert_eq!(report["made"], 40, "{report}");
    assert_eq!(report["never_changed"], json!([]), "{report}");
    let example = &report["groups"][0]["example"]["input"];
    assert!(example["args"][0]["vary"].is_string(), "{report}");
    let again = fixture.json(&args[..3], &example.to_string(), 1);
    assert_eq!(again["given"], 1);
}

#[test]
fn a_mark_asks_for_more_inputs_and_a_sample_does_not() {
    let fixture = Fixture::new(RIGHT).sample("a.txt", "4 5");
    let marked = "{\"args\":[{\"vary\":\"7\"}]}\n";
    let fixed = "{\"args\":[{\"fixed\":\"7\"}]}\n";
    let made = |args: &[&str], stdin| {
        let report = fixture.json(&[args, &["--ignore-stderr"]].concat(), stdin, 0);
        report["made"].as_u64().unwrap()
    };
    let inputs = ["--inputs", "-"];
    let samples = ["--samples", "samples"];
    assert_eq!(made(&inputs, marked), 100);
    assert_eq!(made(&[&inputs[..], &["--extra", "0"]].concat(), marked), 0);
    // Unmarked inputs and samples now auto-vary by default.
    assert_eq!(made(&inputs, "{\"args\":[\"7\"]}\n"), 100);
    assert_eq!(made(&inputs, fixed), 0);
    assert_eq!(made(&samples, ""), 100);
    assert_eq!(made(&[&samples[..], &["--extra", "0"]].concat(), ""), 0);
    assert_eq!(made(&[&samples[..], &["--extra", "3"]].concat(), ""), 3);

    // An auto-varied sample leaves nothing in never_changed.
    let both = [&inputs[..], &samples].concat();
    let report = fixture.json(&[&both[..], &["--ignore-stderr"]].concat(), marked, 0);
    assert_eq!(report["made"], 100);
    assert_eq!(report["never_changed"], json!([]), "{report}");
}

#[test]
fn several_inputs_run_at_once_and_keep_their_order() {
    let fixture = Fixture::new("");
    // Later inputs finish first.
    let slow = "import sys, time\nn = int(sys.argv[1])\ntime.sleep(0.5 - n / 20)\nprint(n)\n";
    fs::write(fixture.0.path().join("old.py"), slow).unwrap();
    let wrong = slow.replace("print(n)", "print('ab'[n % 2])");
    fs::write(fixture.0.path().join("new.py"), wrong).unwrap();
    let inputs: String = (0..8)
        .map(|n| format!("{{\"args\":[\"{n}\"]}}\n"))
        .collect();
    let run = |jobs| {
        let args = ["--inputs", "-", "--extra", "0", "--jobs", jobs];
        fixture.json(&args, &inputs, 1)
    };
    assert_eq!(run("8"), run("1"));
}

#[test]
fn a_mistake_no_given_input_shows_is_found_and_made_small() {
    // Wraps around like a 32-bit number.
    let wrong = RIGHT.replace(
        "    print(f",
        "    total = (total + 2**31) % 2**32 - 2**31\n    print(f",
    );
    let fixture = Fixture::new(&wrong).sample("a.txt", "10 20\n30 40\n");
    let args = ["--samples", "samples", "--ignore-stderr", "--extra", "40"];
    let given = fixture.json(&[&args[..3], &["--extra", "0"]].concat(), "", 0);
    assert_eq!((&given["given"], &given["made"]), (&json!(1), &json!(0)));

    let report = fixture.json(&args, "", 1);
    assert_eq!((&report["given"], &report["made"]), (&json!(1), &json!(40)));
    let example = &report["groups"][0]["example"];
    assert_eq!(example["made"], true);
    // One number and hardly more is left of two lines, and it shows the difference alone.
    let small = example["input"]["stdin"].as_str().unwrap();
    assert!(small.len() <= 21, "{small:?}");
    let again = ["--inputs", "-", "--ignore-stderr", "--extra", "0"];
    let again = fixture.json(&again, &example["input"].to_string(), 1);
    assert_eq!(again["groups"][0]["example"]["new"], example["new"]);
    // The same command finds the same again. How small an example gets may depend on time.
    let twice = fixture.json(&args, "", 1);
    for member in ["same", "different", "tried", "given", "made"] {
        assert_eq!(twice[member], report[member], "{member}");
    }
}

#[test]
fn ignored_stderr_does_not_count_and_is_reported() {
    let fixture = Fixture::new(&RIGHT.replace("usage: total", "how to use: total"));
    let args = ["--inputs", "-", "--extra", "0"];
    assert_eq!(fixture.json(&args, INPUTS, 1)["different"], 1);
    let args = [&args[..], &["--ignore-stderr"]].concat();
    let report = fixture.json(&args, INPUTS, 0);
    assert_eq!(
        (&report["same"], &report["stderr_ignored"]),
        (&json!(3), &json!(1))
    );
    let shown = text(&fixture.run(&args, INPUTS).stdout);
    assert!(
        shown.contains("Note: stderr differed on 1 of the inputs and was not counted.\n"),
        "{shown}"
    );
}

#[test]
fn a_made_input_the_old_program_cannot_finish_is_dropped() {
    let fixture = Fixture::new(RIGHT);
    let hangs = OLD.replace(
        "print(os",
        "if words != ['7']:\n    import time; time.sleep(60)\nprint(os",
    );
    fs::write(fixture.0.path().join("old.py"), hangs).unwrap();
    let args = ["--inputs", "-", "--extra", "2", "--timeout-seconds", "4"];
    let report = fixture.json(&args, "{\"args\":[{\"vary\":\"7\"}]}\n", 0);
    assert_eq!((&report["same"], &report["made"]), (&json!(1), &json!(0)));
    assert!(
        report["notes"][1]
            .as_str()
            .unwrap()
            .starts_with("2 made inputs were dropped"),
        "{report}"
    );
}

#[test]
fn memory_limit_stops_over_limit_program_and_zero_disables_it() {
    let small = "import sys\nprint(int(sys.argv[1]) * 1024 * 1024)\n";
    let allocating = r#"import sys, time
mb = int(sys.argv[1])
if mb > 4:
    buf = bytearray(mb * 1024 * 1024)
    for i in range(0, len(buf), 4096):
        buf[i] = 1
    time.sleep(0.3)
    print(len(buf))
else:
    print(mb * 1024 * 1024)
"#;
    let fixture = Fixture::new(allocating);
    fs::write(fixture.0.path().join("old.py"), small).unwrap();
    let inputs = "{\"args\":[\"1\"]}\n{\"args\":[\"64\"]}\n";
    let report = fixture.json(
        &["--inputs", "-", "--extra", "0", "--memory-mb", "24"],
        inputs,
        1,
    );
    // Normal input passes right beside the over-limit input without crashing ATA.
    assert_eq!(
        (&report["same"], &report["different"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(
        report["groups"][0]["example"]["new"]["exit"],
        json!({"memory_limit_mb": 24})
    );
    let output = fixture.run(
        &["--inputs", "-", "--extra", "0", "--memory-mb", "24"],
        inputs,
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.contains("exceeded memory limit (24 MiB); raise it with --memory-mb"),
        "{shown}"
    );
    let unlimited = fixture.json(
        &["--inputs", "-", "--extra", "0", "--memory-mb", "0"],
        inputs,
        0,
    );
    assert_eq!(unlimited["same"], 2);
}

#[test]
fn programs_that_always_fail_are_pointed_out() {
    let fixture = Fixture::new(RIGHT);
    fs::write(fixture.0.path().join("old.py"), "import sys\nsys.exit(1)\n").unwrap();
    fs::write(fixture.0.path().join("new.py"), "import sys\nsys.exit(1)\n").unwrap();
    let args = ["--inputs", "-", "--extra", "0"];
    let output = fixture.run(&args, INPUTS);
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
    let output = fixture.run(&args, INPUTS);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let shown = text(&output.stdout);
    assert!(
        shown.contains("Note: The old program failed on every input."),
        "{shown}"
    );
}

/// Small functions as Python defines them. The copies below are what a direct translation gives:
/// right for every input in [`HARMLESS`], wrong where the languages differ.
const PYTHON: &str = r#"import sys
def run(mode, text):
    if mode == "round": return round(float(text))
    if mode == "half": return int(text) // 2
    if mode == "next": return int(text) + 1
    if mode == "length": return len(text)
    if mode == "parse": return int(text)
    if mode == "lines": return len(sys.stdin.read().splitlines())
try:
    print(run(*(sys.argv[1:] + [""])[:2]))
except ValueError:
    print("invalid")
"#;

const HARMLESS: &str = concat!(
    r#"{"args":["round",{"vary":"2"}]}"#,
    "\n",
    r#"{"args":["half",{"vary":"7"}]}"#,
    "\n",
    r#"{"args":["next",{"vary":"5"}]}"#,
    "\n",
    r#"{"args":["length",{"vary":"abc"}]}"#,
    "\n",
    r#"{"args":["parse",{"vary":"12"}]}"#,
    "\n",
    r#"{"args":["lines"],"stdin":{"vary":"a\nb\n"}}"#,
    "\n",
);

/// An input without its marks.
fn unmarked(input: &Value) -> Value {
    let plain = |value: &Value| value.get("vary").unwrap_or(value).clone();
    let mut input = input.clone();
    if let Some(stdin) = input.get_mut("stdin") {
        *stdin = plain(stdin);
    }
    let args = input["args"].as_array_mut().unwrap();
    args.iter_mut()
        .for_each(|argument| *argument = plain(argument));
    input
}

/// Whether the copy started by `new` agrees with Python on the harmless inputs, and differs on
/// all of `expected` once inputs are made from them.
fn finds_what_differs(fixture: &Fixture, new: &str, expected: &[Value]) {
    fs::write(fixture.0.path().join("old.py"), PYTHON).unwrap();
    fs::write(fixture.0.path().join("inputs"), HARMLESS).unwrap();
    let diff = |extra, exit| {
        let output = Command::new(ata_testkit::ata_bin())
            .current_dir(fixture.0.path())
            .args([
                "--json",
                "diff",
                "python3 old.py",
                new,
                "--inputs",
                "inputs",
            ])
            .args(["--ignore-stderr", "--extra", extra])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(exit), "{new}: {output:?}");
        parse_strict(&text(&output.stdout)).unwrap()
    };
    assert_eq!(diff("0", 0)["same"], 6);
    let report = diff("260", 1);
    let differing: Vec<_> = report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["inputs"].as_array().unwrap())
        .map(|member| unmarked(&member["input"]))
        .collect();
    // Plain examples come before those that people rarely type.
    let groups = report["groups"].as_array().unwrap().iter();
    let plain: Vec<_> = groups
        .map(|group| {
            // Bytes that are not UTF-8 are written as Base64, which only looks plain.
            let input = group["example"]["input"].to_string();
            input.is_ascii() && !input.contains("$bytes")
        })
        .collect();
    assert!(plain.is_sorted_by(|one, next| one >= next), "{report}");
    for input in expected {
        assert!(differing.contains(input), "{new}: {input} in {differing:?}");
    }
}

#[test]
fn a_node_copy_differs_where_the_language_does() {
    let fixture = Fixture::new("");
    let copy = r#"const [mode, text = ""] = process.argv.slice(2);
const run = {
  round: () => Math.round(Number(text)),
  half: () => Math.trunc(Number(text) / 2),
  next: () => Number(text) + 1,
  length: () => text.length,
  parse: () => parseInt(text),
  lines: () => require("fs").readFileSync(0, "utf8").split("\n").length - 1,
};
const result = run[mode]();
console.log(Number.isNaN(result) ? "invalid" : String(result));
"#;
    fs::write(fixture.0.path().join("new.js"), copy).unwrap();
    finds_what_differs(
        &fixture,
        "node new.js",
        &[
            // To even or up, down or towards zero, exact or a double.
            json!({"args": ["round", "2.5"]}),
            json!({"args": ["half", "-7"]}),
            json!({"args": ["next", "9007199254740993"]}),
            // An empty text is 0, and a number may have letters after it.
            json!({"args": ["next", ""]}),
            json!({"args": ["parse", "12abc"]}),
            json!({"args": ["parse", "1_000"]}),
            // Characters or UTF-16 units.
            json!({"args": ["length", "abc😀"]}),
            json!({"args": ["lines"], "stdin": "a\nb"}),
        ],
    );
}

#[test]
fn a_go_copy_differs_where_the_language_does() {
    let fixture = Fixture::new("");
    let copy = r#"package main

import (
	"bufio"
	"fmt"
	"math"
	"os"
	"strconv"
)

func main() {
	mode, text := os.Args[1], ""
	if len(os.Args) > 2 {
		text = os.Args[2]
	}
	whole, err := strconv.ParseInt(text, 10, 64)
	switch mode {
	case "round":
		var number float64
		number, err = strconv.ParseFloat(text, 64)
		whole = int64(math.Round(number))
	case "half":
		whole /= 2
	case "next":
		whole++
	case "length":
		whole, err = int64(len(text)), nil
	case "lines":
		whole, err = 0, nil
		for lines := bufio.NewScanner(os.Stdin); lines.Scan(); {
			whole++
		}
	}
	if err != nil {
		fmt.Println("invalid")
		return
	}
	fmt.Println(whole)
}
"#;
    fs::write(fixture.0.path().join("new.go"), copy).unwrap();
    build(&fixture, "go", &["build", "-o", "new-go", "new.go"]);
    finds_what_differs(
        &fixture,
        "./new-go",
        &[
            json!({"args": ["round", "2.5"]}),
            json!({"args": ["half", "-7"]}),
            // More than 64 bits, and characters or bytes.
            json!({"args": ["next", "9223372036854775808"]}),
            json!({"args": ["length", "abcé"]}),
            json!({"args": ["parse", " 12"]}),
            json!({"args": ["lines"], "stdin": "a\nb\u{2028}x\u{c}x\rx\n"}),
        ],
    );
}

#[test]
fn a_rust_copy_differs_where_the_language_does() {
    let fixture = Fixture::new("");
    let copy = r#"use std::{env, io};
fn run(mode: &str, text: &str) -> Option<i64> {
    let whole = || text.parse::<i32>().ok();
    Some(match mode {
        "round" => text.parse::<f64>().ok()?.round() as i64,
        "half" => (whole()? / 2).into(),
        "next" => (whole()? + 1).into(),
        "length" => text.len() as i64,
        "parse" => whole()?.into(),
        _ => io::read_to_string(io::stdin()).unwrap().lines().count() as i64,
    })
}
fn main() {
    let args: Vec<_> = env::args().chain([String::new()]).collect();
    match run(&args[1], &args[2]) {
        Some(result) => println!("{result}"),
        None => println!("invalid"),
    }
}
"#;
    fs::write(fixture.0.path().join("new.rs"), copy).unwrap();
    build(&fixture, "rustc", &["-o", "new-rust", "new.rs"]);
    finds_what_differs(
        &fixture,
        "./new-rust",
        &[
            json!({"args": ["round", "2.5"]}),
            json!({"args": ["round", "NaN"]}),
            json!({"args": ["half", "-7"]}),
            json!({"args": ["next", "2147483648"]}),
            json!({"args": ["length", "abcé"]}),
            json!({"args": ["parse", "٣"]}),
            // Not UTF-8: Python fails too, but with another exit code.
            json!({"args": ["lines"], "stdin": {"$bytes": "YQpiCv8="}}),
        ],
    );
}

fn build(fixture: &Fixture, compiler: &str, args: &[&str]) {
    let output = Command::new(compiler)
        .current_dir(fixture.0.path())
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{compiler}: {output:?}");
}

#[cfg(unix)]
#[test]
fn identical_signal_crashes_on_both_sides_are_not_checked() {
    let crash = "import os, signal\nos.kill(os.getpid(), signal.SIGABRT)\n";
    let fixture = Fixture::new(crash);
    fs::write(fixture.0.path().join("old.py"), crash).unwrap();
    let report = fixture.json(&["--inputs", "-", "--extra", "0"], "{\"args\":[]}\n", 2);
    assert_eq!(report["same"], 0, "{report}");
    assert_eq!(report["different"], 0, "{report}");
    let not_checked = report["not_checked"].as_array().unwrap();
    assert_eq!(not_checked.len(), 1, "{report}");
    assert!(
        not_checked[0]["reason"]
            .as_str()
            .unwrap()
            .contains("signal"),
        "{report}"
    );
}
