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
    let args = ["--samples", "samples", "--inputs", "-"];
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

#[test]
fn programs_that_write_files_run_alone_and_marks_still_hold() {
    let fixture = Fixture::new("");
    // Both only add to a log, and one rounds halves up.
    let writes =
        "import math, sys\nopen('log', 'a').write('x')\nprint(ROUND(float(sys.argv[1])))\n";
    for (name, round) in [
        ("old.py", "round"),
        ("new.py", "(lambda x: math.floor(x + 0.5))"),
    ] {
        let program = writes.replace("ROUND", round);
        fs::write(fixture.0.path().join(name), program).unwrap();
    }
    let report = fixture.json(
        &["--inputs", "-", "--ignore-stderr", "--extra", "20"],
        "{\"args\":[{\"vary\":\"2\"}]}\n",
        1,
    );
    assert_eq!(
        (&report["made"], &report["not_run"]),
        (&json!(20), &json!(0))
    );
    let note = "The programs change files in this folder, so the inputs ran one at a time";
    let notes = report["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|text| text.as_str().unwrap().starts_with(note)),
        "{report}"
    );
    let mut files: Vec<_> = fs::read_dir(fixture.0.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["log", "new.py", "old.py", "samples"]);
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

/// Runs the same program on both sides, except that the new one prints more.
fn files_after(
    program: &str,
    inputs: &str,
    extra: &[&str],
    files: &[&str],
) -> (String, Vec<String>) {
    let fixture = Fixture::new(&format!("{program}print('new')\n"));
    let folder = fixture.0.path();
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
        assert_eq!(names, ["result"], "{extra:?}");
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
fn files_that_only_made_inputs_write_are_noticed() {
    let late = "Note: Inputs that ATA made changed files in this folder, and no given input did. ATA stopped there. ";
    let early = "Note: The programs change files in this folder, so the inputs ran one at a time";
    // The given value writes nothing.
    let sometimes = "import sys\nif sys.argv[1] != '5': open('f_' + str(len(sys.argv[1])), 'w')\nprint(sys.stdin.read())\n";
    let input = "{\"args\":[{\"vary\":\"5\"}],\"stdin\":\"a 1\\nb 2\\n\"}\n";
    let args = ["--extra", "100", "--jobs", "1"];
    let (shown, _) = files_after(sometimes, input, &args, &[]);
    // It looks after every four inputs.
    assert!(
        shown.contains(&format!("{late}96 more inputs were not run")),
        "{shown}"
    );
    assert!(
        shown.starts_with("Compared 1 input and 4 made from it"),
        "{shown}"
    );

    // A variable can name a file as well, and a hidden file is a file.
    let variable = "import os, sys\nopen(os.environ['OUT'], 'w')\nprint(sys.stdin.read())\n";
    let input = "{\"args\":[],\"stdin\":\"a 1\\n\",\"env\":{\"OUT\":\".report\"}}\n";
    let (shown, names) = files_after(variable, input, &["--extra", "60"], &[]);
    assert!(shown.contains(early), "{shown}");
    assert_eq!(names, [".report"]);
}

#[test]
fn shrinking_stops_when_it_changes_files() {
    // Neither the given inputs nor the one made from them are short enough to write.
    let short = "import sys\ntext = sys.stdin.read()\nif len(text) < 20: open('short', 'a').write('x')\nprint(text[:1])\n";
    let fixture = Fixture::new(&short.replace(
        "text[:1]",
        "text[:1] + '!' * (1 + text.count('b')) * (len(text) >= 20)",
    ));
    fs::write(fixture.0.path().join("old.py"), short).unwrap();
    let inputs: String = ["a", "b"]
        .map(|letter| {
            let text = format!("{letter} ").repeat(50);
            format!("{{\"args\":[],\"stdin\":{{\"vary\":\"{text}\\n\"}}}}\n")
        })
        .concat();
    let args = ["--inputs", "-", "--extra", "1", "--jobs", "1"];
    let report = fixture.json(&args, &inputs, 1);
    assert_eq!(
        (&report["made"], &report["not_run"]),
        (&json!(1), &json!(0))
    );
    assert!(report["groups"].as_array().unwrap().len() > 1, "{report}");
    let notes = report["notes"].to_string();
    assert!(notes.contains("ATA stopped there. Check"), "{notes}");
    // One input for each program, and no other group is tried after that.
    let runs = fs::read_to_string(fixture.0.path().join("short")).unwrap();
    assert_eq!(runs, "xx");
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
    // The programs differ, and still each runs once.
    files_after(counts, &input, &[], &[]);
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
    let plain = "{\"args\":[\"7\"]}\n";
    let report = fixture.json(&args, plain, 0);
    assert_eq!(report["made"], 0);
    assert_eq!(report["never_changed"], json!([{"input": {"args": ["7"]}}]));
    let note = report["notes"][1].as_str().unwrap();
    assert!(
        note.starts_with("Never changed, apart from what … stands for: 7. "),
        "{note}"
    );
    let how = "{\"vary\":\"2.5\"}";
    assert!(report["next"].as_str().unwrap().contains(how));
    // The same is said before anyone asks for more.
    let report = fixture.json(&args[..3], plain, 0);
    assert!(report["next"].as_str().unwrap().contains(how));
    // A stdin needs a mark as well, and a mark in one input does not hide the other.
    let one = "{\"args\":[{\"vary\":\"7\"}]}\n{\"args\":[],\"stdin\":\"1 2\"}\n";
    let report = fixture.json(&args, one, 1);
    let kept = json!([{"input": {"args": [], "stdin": "1 2"}}]);
    assert_eq!(report["never_changed"], kept);
    let stdin = report["groups"].to_string();
    assert!(!stdin.contains("stdin\":{\"vary"), "{report}");

    let report = fixture.json(&args, "{\"args\":[{\"vary\":\"7\"}]}\n", 1);
    assert_eq!(report["made"], 40);
    assert_eq!(report["never_changed"], json!([]));
    // The example can be given back with its mark.
    let example = &report["groups"][0]["example"]["input"];
    assert!(example["args"][0]["vary"].is_string(), "{report}");
    let again = fixture.json(&args[..3], &example.to_string(), 1);
    assert_eq!(again["given"], 1);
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
    let small = example["input"]["stdin"]["vary"].as_str().unwrap();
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
