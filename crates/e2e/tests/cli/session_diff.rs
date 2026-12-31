//! `ata diff` without commands and `ata add`, in a project that `ata start` has set up.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use ata_runtime::RuntimeConfig;
use ata_testkit::{INC_PROGRAM, install_test_tool};
use ata_types::{
    api::{AgentKernelApi as _, DecideRequest, ProposePolicyRequest, UnitRequest},
    json::{
        canonical_json, parse_strict,
        serde_json::{Value, json},
    },
    scenario::Scenario,
    value::{Data, Value as WireValue},
};

use super::start::{Project, RIGHT, START};

const LAST: &str = ".ata/work/last-diff.json";

impl Project {
    fn last(&self) -> Value {
        parse_strict(&self.read(LAST)).unwrap()
    }

    pub(super) fn message(&self, args: &[&str]) -> String {
        let error = self.ata(args, 2);
        error["message"].as_str().unwrap().to_owned()
    }

    pub(super) fn shown(&self, args: &[&str]) -> String {
        let output = self.command(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap()
    }

    pub(super) fn add(&self, lines: &str) -> Value {
        self.write("more.jsonl", lines);
        self.ata(&["add", "more.jsonl"], 0)
    }

    pub(super) fn config(&self) -> RuntimeConfig {
        RuntimeConfig {
            authority_dir: Some(self.config.path().join("authority")),
            ..RuntimeConfig::default()
        }
    }
}

#[test]
fn a_mistake_is_found_with_the_recorded_inputs_and_the_answer_is_kept() {
    let project = Project::new();
    project.start(&[], 0);
    let right = project.ata(&["diff", "--extra", "0"], 0);
    assert_eq!((&right["given"], &right["same"]), (&json!(3), &json!(3)));
    assert_eq!(right["part"], "main");
    let notes = right["notes"].to_string();
    assert!(notes.contains("--pass-env"), "{notes}");
    assert!(
        right["next"]
            .as_str()
            .unwrap()
            .ends_with("ata --final main"),
        "{right}"
    );
    assert_eq!(project.last()["result"], right);

    project.write("port/new.py", &RIGHT.replace("* value", "* value + 1"));
    // One of the recorded inputs is marked.
    let wrong = project.ata(&["diff"], 1);
    assert_eq!(wrong["made"], 100, "{wrong}");
    assert_eq!(wrong["groups"][0]["differs"], json!(["stdout"]));
    let last = project.last();
    assert_eq!((&last["part"], &last["result"]), (&json!("main"), &wrong));
    assert!(last["at"].is_string());
    let shown = project.shown(&["diff", "main", "--extra", "0"]);
    assert!(
        shown.starts_with("Compared 3 recorded inputs: 1 the same, 2 different\n"),
        "{shown}"
    );
    assert_eq!(project.last()["result"]["made"], 0);

    let other = project.message(&["diff", "python3 src/old.py"]);
    assert!(
        other.contains("only main") && other.contains("OLD NEW"),
        "{other}"
    );
    let inputs = project.message(&["diff", "--inputs", "inputs.jsonl"]);
    assert!(inputs.contains("ata add FILE"), "{inputs}");
}

#[test]
fn the_saved_options_are_used() {
    let project = Project::new();
    let noisy = |text: &str| {
        format!(
            "{RIGHT}open('log', 'w').write('{text}')\nopen('data.json', 'w').write('{{ \"a\":1}}')\nprint('{text}', file=sys.stderr)\n"
        )
    };
    project.write("src/old.py", &noisy("one").replace("{ \"a\"", "{\"a\""));
    project.write("port/new.py", &noisy("two"));
    let options = [
        "--ignore-file",
        "log",
        "--ignore-stderr",
        "--read-with",
        "data.json=python3 -m json.tool {}",
    ];
    project.start(&[], 0);
    let without = project.ata(&["diff", "--extra", "0"], 1);
    assert_eq!(
        without["groups"][0]["differs"],
        json!(["stderr", "files"]),
        "{without}"
    );
    // Options of one run are not kept.
    project.ata(&[&["diff", "--extra", "0"], &options[..]].concat(), 0);
    project.ata(&["diff", "--extra", "0"], 1);
    project.ata(&[&["start"], &options[..]].concat(), 0);
    let with = project.ata(&["diff", "--extra", "0"], 0);
    assert_eq!(with["stderr_ignored"], 2, "{with}");
}

#[test]
fn a_new_program_is_built_first() {
    let project = Project::new();
    fs::remove_dir_all(project.path("port")).unwrap();
    let start = [
        "start",
        "--old",
        "python3 src/old.py",
        "--new",
        "python3 port/out/new.py",
        "--build",
        "python3 build.py",
        "--shared",
        "data",
        "--inputs",
        "inputs.jsonl",
    ];
    project.ata(&start, 0);
    let error = project.message(&["diff"]);
    assert!(error.contains("could not be built"), "{error}");
    assert!(error.contains("nothing was compared"), "{error}");
    // An older answer must not stay.
    assert_eq!(project.last()["error"]["message"], error);

    project.write("port/new.txt", RIGHT);
    project.write(
        "port/build.py",
        "import os, shutil\nos.makedirs('out', exist_ok=True)\nshutil.copy('new.txt', 'out/new.py')\n",
    );
    project.ata(&["diff", "--extra", "0"], 0);
    project.write("port/new.txt", &RIGHT.replace("* value", "* 2"));
    project.ata(&["diff", "--extra", "0"], 1);
}

#[test]
fn a_missing_or_damaged_working_file_is_explained() {
    let project = Project::new();
    let nothing = project.message(&["diff"]);
    assert!(nothing.contains("ata start --old"), "{nothing}");
    assert!(nothing.contains("ata diff OLD NEW"), "{nothing}");

    project.start(&["--ignore-stderr"], 0);
    fs::remove_dir_all(project.path(".ata/work")).unwrap();
    let rebuilt = project.ata(&["diff"], 0);
    // The mark is gone with the file, yet auto-vary still makes extra inputs.
    assert_eq!(
        (&rebuilt["given"], &rebuilt["made"]),
        (&json!(3), &json!(100))
    );
    let notes = rebuilt["notes"].to_string();
    assert!(notes.contains("first ata start command again"), "{notes}");

    project.write("ata/ata-manifest.json", "{}");
    let neither = project.message(&["diff"]);
    assert!(
        neither.contains("ata/ata-manifest.json cannot be read"),
        "{neither}"
    );

    for damaged in ["{", "{\"old\": 1}"] {
        project.write(".ata/work/diff.json", damaged);
        for args in [&["diff"][..], &["add", "inputs.jsonl"]] {
            let message = project.message(args);
            assert!(message.contains(".ata/work/diff.json"), "{message}");
            assert!(message.contains("delete it"), "{message}");
        }
    }
}

/// Every event of the migration history.
fn events(project: &Project) -> String {
    let mut found = String::new();
    for entry in fs::read_dir(project.path(".ata")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            found += &fs::read_to_string(&path).unwrap();
        }
    }
    assert!(!found.is_empty());
    found
}

/// A migration of the Python function `inc` with a manifest that ATA did not write.
fn functions(inputs: &[i64], change: impl FnOnce(&mut Value)) -> Project {
    functions_of(INC_PROGRAM, inputs, change)
}

/// As [`functions`], with another original.
fn functions_of(original: &str, inputs: &[i64], change: impl FnOnce(&mut Value)) -> Project {
    let project = Project::new();
    project.write("src/subject.py", original);
    install_test_tool(project.path("tool"), inputs, &["result"]);
    let mut manifest = parse_strict(&project.read("tool/ata-manifest.json")).unwrap();
    change(&mut manifest);
    project.write(
        "tool/ata-manifest.json",
        &canonical_json(&manifest).unwrap(),
    );
    let manifest = [
        "--manifest",
        "tool/ata-manifest.json",
        "--workspace",
        "port",
    ];
    let started = project.ata(&[&["start"], &manifest[..]].concat(), 0);
    let guide = started["guide"].to_string() + started["next"].as_str().unwrap();
    assert!(guide.contains("ata diff"), "{started}");
    assert!(!guide.contains("ata compare"), "{started}");
    project
}

/// A scenario body for one call of `inc`.
fn call(argument: i64) -> String {
    let body = json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [argument]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}},
    });
    format!("{body}\n")
}

#[test]
fn function_calls_of_a_manifest_are_compared_with_the_recording() {
    let project = functions(&[-1, 1, 5], |_| {});
    project.write("port/subject.py", &INC_PROGRAM.replace("n + 1", "n + 2"));
    let before = events(&project);
    let wrong = project.ata(&["diff"], 1);
    assert_eq!(
        (
            &wrong["part"],
            &wrong["inputs"],
            &wrong["same"],
            &wrong["different"]
        ),
        (&json!("inc"), &json!(3), &json!(1), &json!(2)),
        "{wrong}"
    );
    let groups = wrong["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{wrong}");
    assert_eq!(groups[0]["count"], 2, "{wrong}");
    let example = &groups[0]["example"];
    let input = &example["input"]["steps"][0]["input"]["$map"][1];
    assert_eq!(input, &json!(["args", [1]]), "{wrong}");
    assert_eq!(example["difference"]["expected"]["text"], "2", "{wrong}");
    assert_eq!(example["difference"]["actual"]["text"], "3", "{wrong}");
    assert_eq!(project.last()["result"], wrong);
    let shown = project.shown(&["diff", "inc"]);
    assert!(
        shown.contains("1. 2 inputs differ in return value"),
        "{shown}"
    );
    assert!(
        shown.contains("1. call {\"fn\": \"inc\", \"args\": [1]}"),
        "{shown}"
    );
    assert!(shown.contains("old: 2\n    new: 3\n"), "{shown}");
    let status = project.shown(&[]);
    assert!(
        status.contains("first difference: return value"),
        "{status}"
    );

    project.write("port/subject.py", INC_PROGRAM);
    let right = project.ata(&["diff"], 0);
    assert_eq!((&right["same"], &right["groups"]), (&json!(3), &json!([])));
    assert!(
        right["next"].as_str().unwrap().ends_with("ata --final inc"),
        "{right}"
    );
    // Only the working files say that something was compared.
    assert_eq!(events(&project), before);
    let status = project.ata(&[], 0);
    assert_eq!(status["units"][0]["last_check"], Value::Null, "{status}");
    assert_eq!(status["units"][0]["inputs"], 3, "{status}");

    let other = project.message(&["diff", "other"]);
    assert!(other.contains("only inc"), "{other}");
}

#[test]
fn only_two_commands_take_the_options_of_ata_diff() {
    let project = functions(&[1], |_| {});
    for options in [
        &["--extra", "5"][..],
        &["--extra", "0"],
        &["--read-with", "*.json=jq . {}"],
        &["--ignore-file", "log"],
        &["--ignore-stderr"],
        &["--timeout-seconds", "3"],
        &["--jobs", "2"],
    ] {
        let refused = project.message(&[&["diff"], options].concat());
        assert!(refused.starts_with(options[0]), "{refused}");
        assert!(
            refused.contains("only be used with two commands"),
            "{refused}"
        );
    }
    assert!(!project.path(LAST).exists());
    // Saving a generator is allowed on hand-written manifests (used by ata --final).
    project.write("gen.py", "print()\n");
    let saved = project.ata(&["add", "python3 gen.py", "--as", "generator"], 0);
    assert_eq!(saved["as"], "generator", "{saved}");
    assert_eq!(saved["next"], "ata --final inc", "{saved}");
    project.ata(
        &["add", "python3 gen.py", "--as", "generator", "--remove"],
        0,
    );
}

#[test]
fn for_other_error_texts_the_agent_proposes_and_goes_on() {
    let bad = RIGHT.replace("negative amount", "bad amount");
    let commands = Project::new();
    commands.start(&[], 0);
    // The same programs with a manifest that ATA did not write, compared with the recording.
    let recording = Project::new();
    recording.write(
        "tool/ata-manifest.json",
        &commands.read("ata/ata-manifest.json"),
    );
    let pool = ["2", "-1"].map(|argument| {
        let input = parse_strict(body(argument, "").trim()).unwrap();
        canonical_json(&Scenario::from_body(input).unwrap().to_json()).unwrap() + "\n"
    });
    recording.write("tool/inputs.jsonl", &pool.concat());
    let manifest = [
        "--manifest",
        "tool/ata-manifest.json",
        "--workspace",
        "port",
    ];
    recording.ata(&[&["start"], &manifest[..]].concat(), 0);

    for project in [commands, recording] {
        project.write("port/new.py", &bad);
        let answer = project.ata(&["diff"], 1);
        let next = answer["next"].as_str().unwrap();
        for part in [
            "propose it yourself, without asking: ata propose main --ignore-stderr --reason",
            "go on and run ata --final main",
            "only the decision is the person's",
        ] {
            assert!(next.contains(part), "{part} not in {next}");
        }
        // Another difference beside it has to be fixed first.
        project.write("port/new.py", &bad.replace("* value", "+ value"));
        let answer = project.ata(&["diff"], 1);
        let next = answer["next"].as_str().unwrap();
        assert!(next.starts_with("fix the new program"), "{next}");
        assert!(!next.contains("--ignore-stderr"), "{next}");
    }
}

#[test]
fn a_new_program_that_gives_no_result_is_not_called_the_same() {
    let project = functions(&[1, 5], |_| {});
    // It stops the driver on one input.
    let stops = INC_PROGRAM.replace(
        "def inc(n):\n",
        "import os\ndef inc(n):\n    n == 5 and os._exit(3)\n",
    );
    project.write("port/subject.py", &stops);
    let output = project.command(&["diff", "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let last = project.last();
    let message = last["error"]["message"].as_str().unwrap();
    assert!(message.contains("nothing was compared"), "{last}");

    fs::remove_file(project.path("src/subject.py")).unwrap();
    project.write("src/subject.py", &format!("{INC_PROGRAM}# changed\n"));
    project.write("port/subject.py", INC_PROGRAM);
    let changed = project.ata(&["diff"], 0);
    let notes = changed["notes"].to_string();
    assert!(notes.contains("the original changed"), "{changed}");
    assert!(
        changed["next"]
            .as_str()
            .unwrap()
            .contains("ata start --again"),
        "{changed}"
    );
}

#[test]
fn one_input_without_a_result_is_named_and_the_others_are_compared() {
    let original = format!("{INC_PROGRAM}def twice(n):\n    return n * 2\n");
    let project = functions_of(&original, &[1, 5], |_| {});
    project.add(&call(7).replace("\"inc\"", "\"twice\""));
    // The new program has no `twice`.
    project.write("port/subject.py", INC_PROGRAM);
    let report = project.ata(&["diff"], 2);
    assert_eq!(
        (&report["given"], &report["same"], &report["different"]),
        (&json!(3), &json!(2), &json!(0)),
        "{report}"
    );
    let [missing] = report["not_checked"].as_array().unwrap().as_slice() else {
        panic!("{report}");
    };
    assert!(missing.to_string().contains("twice"), "{report}");
}

#[test]
fn an_input_that_the_rules_leave_out_entirely_is_not_called_the_same() {
    let project = functions(&[1, 5], |_| {});
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {"all": {"category": "excluded", "selector": {"path": "after-call:$"}}},
    });
    project.write("contract.json", &contract.to_string());
    let args = [
        "propose",
        "inc",
        "--contract",
        "contract.json",
        "--reason",
        "all",
    ];
    let proposed = project.ata(&args, 0);
    project.decide(proposed["proposal"]["id"].as_str().unwrap(), true);
    project.write("port/subject.py", &INC_PROGRAM.replace("n + 1", "'wrong'"));
    let report = project.ata(&["diff"], 2);
    assert_eq!(
        (
            &report["same"],
            report["not_checked"].as_array().unwrap().len()
        ),
        (&json!(0), 2),
        "{report}"
    );
    assert!(
        report["not_checked"].to_string().contains("exclude"),
        "{report}"
    );
}

#[test]
fn a_hidden_input_of_a_manifest_never_runs_in_ata_diff() {
    // Far apart, so that no output of a shown input looks like the hidden one.
    let numbers = [700_100, 700_200, 700_300, 700_400];
    let project = functions(&numbers, |manifest| {
        manifest["targets"]["target"]["policy"] =
            json!({"hidden_count": 1, "sealed": {"batch_size": 0}});
    });
    let ran = project.config.path().join("ran.log");
    let program = |body: &str| {
        let log = format!(
            "import sys\ndef inc(n):\n    print('got', n, file=sys.stderr)\n    print(n, file=open({ran:?}, 'a'))\n"
        );
        INC_PROGRAM
            .replace("def inc(n):\n", &log)
            .replace("n + 1", body)
    };
    project.write("port/subject.py", &program("n + 1"));

    let undrawn = project.message(&["diff"]);
    assert!(undrawn.contains("hides"), "{undrawn}");
    assert!(undrawn.contains("ata --final inc"), "{undrawn}");
    assert!(!ran.exists());

    project.ata(&["--final"], 0);
    let listed = project.ata(&["inputs"], 0);
    let listed = listed["units"][0]["inputs"].to_string();
    let hidden: Vec<_> = numbers
        .iter()
        .map(i64::to_string)
        .filter(|number| !contains_token(&listed, number))
        .collect();
    let [hidden] = hidden.as_slice() else {
        panic!("{hidden:?} of {listed}");
    };
    for (body, exit) in [("n + 1", 0), ("n + 2", 1), ("undefined", 1)] {
        project.write("port/subject.py", &program(body));
        fs::write(&ran, "").unwrap();
        let report = project.command(&["diff", "--json"]).output().unwrap();
        assert_eq!(report.status.code(), Some(exit), "{report:?}");
        let text = project.shown(&["diff"]);
        let ran = fs::read_to_string(&ran).unwrap();
        assert!(contains_token(&ran, "700100") || contains_token(&ran, "700200"));
        for said in [
            String::from_utf8(report.stdout).unwrap(),
            String::from_utf8(report.stderr).unwrap(),
            text,
            project.read(LAST),
            ran,
        ] {
            assert!(!contains_token(&said, hidden), "{hidden} in {said}");
        }
    }
}

#[test]
fn a_manifest_takes_scenario_bodies_at_the_start_and_later() {
    let project = Project::new();
    project.write("src/subject.py", INC_PROGRAM);
    install_test_tool(project.path("tool"), &[], &["result"]);
    let manifest = [
        "--manifest",
        "tool/ata-manifest.json",
        "--workspace",
        "port",
    ];
    let start = [&["start"], &manifest[..], &["--inputs", "bodies.jsonl"]].concat();

    project.write("bodies.jsonl", "{\"args\":[\"2\"]}\n");
    let plain = project.message(&start);
    assert!(plain.contains("scenario body"), "{plain}");
    assert!(plain.contains("ata add --help"), "{plain}");
    assert!(!project.path(".ata").exists());

    project.write("bodies.jsonl", &(call(1) + &call(2) + &call(2)));
    let started = project.ata(&start, 0);
    assert_eq!(started["repeated_inputs"], 1, "{started}");
    assert_eq!(started["recording"]["recorded"][0]["added"], 2, "{started}");
    assert_eq!(
        started["recording"]["without_inputs"],
        json!([]),
        "{started}"
    );
    assert_eq!(project.read("tool/pool.jsonl"), "");
    // It goes on from where it stopped.
    project.write("bodies.jsonl", &(call(2) + &call(3)));
    let more = project.ata(&start, 0);
    assert_eq!(more["recording"]["recorded"][0]["added"], 1, "{more}");
    let wrong_part = project.message(&["start", "--inputs", "bodies.jsonl", "--part", "x"]);
    assert!(wrong_part.contains("only inc"), "{wrong_part}");

    let plain = project.message(&["add", "inputs.jsonl"]);
    assert!(plain.contains("scenario body"), "{plain}");
    let added = project.add(&call(4));
    assert_eq!(
        (&added["added"], &added["next"]),
        (&json!(1), &json!("ata diff inc"))
    );
    project.write("port/subject.py", INC_PROGRAM);
    assert_eq!(project.ata(&["diff"], 0)["same"], 4);

    // The inputs of a pool are recorded too, and the pool file stays as it is.
    let pooled = Project::new();
    pooled.write("src/subject.py", INC_PROGRAM);
    install_test_tool(pooled.path("tool"), &[7], &["result"]);
    let pool = pooled.read("tool/pool.jsonl");
    pooled.write("bodies.jsonl", &call(8));
    let both = pooled.ata(&start, 0);
    let recorded = both["recording"]["recorded"].as_array().unwrap();
    assert_eq!(recorded.len(), 1, "{both}");
    assert_eq!(pooled.read("tool/pool.jsonl"), pool);
    let listed = pooled.ata(&["inputs"], 0);
    assert_eq!(listed["units"][0]["inputs"].as_array().unwrap().len(), 2);
}

/// A scenario body for one run of the program.
pub(super) fn body(argument: &str, stdin: &str) -> String {
    let mut input = vec![json!(["args", [argument]])];
    if !stdin.is_empty() {
        let data = Data::Bytes(stdin.into());
        input.push(json!(["stdin", WireValue { data, native: None }.to_json()]));
    }
    let body = json!({
        "steps": [{"action": "run", "input": {"$map": input}}],
        "points": {"end": {
            "after_step": 0,
            "components": ["stdout", "stderr", "exit_code", "changed_files"],
        }},
    });
    format!("{body}\n")
}

#[test]
fn added_inputs_and_marks_are_used_from_then_on() {
    let project = Project::new();
    project.write("inputs.jsonl", "{\"args\":[\"2\"]}\n");
    project.start(&[], 0);
    // Wrong only above every recorded input; with --extra 0 it passes, and auto-vary catches it.
    let wrong = RIGHT.replace("* value)", "* value + (value > 1000))");
    project.write("port/new.py", &wrong);
    assert_eq!(project.ata(&["diff", "--extra", "0"], 0)["made"], 0);
    assert_eq!(project.ata(&["diff"], 1)["made"], 100);

    let lines = format!(
        "{{\"args\":[\"8\"]}}\n{}{{\"args\":[\"8\"]}}\n{{\"args\":[\"2\"]}}\n",
        body("9", "")
    );
    let added = project.add(&lines);
    assert_eq!(
        (
            &added["added"],
            &added["known"],
            &added["repeated"],
            &added["next"]
        ),
        (&json!(2), &json!(1), &json!(1), &json!("ata diff")),
        "{added}"
    );
    assert_eq!(project.ata(&["diff", "--extra", "0"], 0)["given"], 3);

    // A mark for a known input.
    let marked = project.add("{\"args\":[{\"vary\":\"2\"}]}\n");
    assert_eq!((&marked["added"], &marked["known"]), (&json!(0), &json!(1)));
    let found = project.ata(&["diff"], 1);
    assert_eq!((&found["given"], &found["made"]), (&json!(3), &json!(100)));
    assert_eq!(project.ata(&["diff", "--extra", "0"], 0)["made"], 0);

    // What is recorded counts in the final check.
    project.add("{\"args\":[\"5000\"]}\n");
    project.ata(&["diff", "main", "--extra", "0"], 1);
    project.ata(&["--final"], 1);

    let before = project.read(".ata/work/diff.json");
    for (lines, expected) in [
        ("{\"args\":[]}\nx\n", "inputs line 2: "),
        ("", "the inputs are empty"),
        ("{\"args\":[\"3\"],\"steps\":[]}\n", "inputs line 1: "),
    ] {
        project.write("more.jsonl", lines);
        let message = project.message(&["add", "more.jsonl"]);
        assert!(message.contains(expected), "{message}");
    }
    let part = project.message(&["add", "inputs.jsonl", "--part", "other"]);
    assert!(part.contains("only main"), "{part}");
    assert_eq!(project.read(".ata/work/diff.json"), before);
}

#[test]
fn an_input_that_cannot_be_recorded_is_named() {
    let project = Project::new();
    project.write(
        "src/old.py",
        "import sys, time\nprint(time.time_ns() if sys.argv[1] == '77' else 1)\n",
    );
    project.start(&[], 0);
    project.write("more.jsonl", "{\"args\":[\"77\"]}\n{\"args\":[\"78\"]}\n");
    let message = project.message(&["add", "more.jsonl"]);
    assert!(message.contains("the input 77;"), "{message}");
    assert!(message.contains("fixed date or seed"), "{message}");
    assert_eq!(project.ata(&["diff", "--extra", "0"], 1)["given"], 3);
}

#[test]
fn samples_that_were_recorded_are_not_changed_without_being_asked() {
    let project = Project::new();
    let program = "import sys\nprint(sum(map(int, sys.stdin.read().split())))\n";
    project.write("src/old.py", program);
    project.write("port/new.py", program);
    project.write("samples/a.txt", "4 5");
    let start = [&START[..7], &["--samples", "samples"]].concat();
    project.ata(&start, 0);
    // Recorded samples auto-vary by default; --extra 0 keeps only the sample.
    let plain = project.ata(&["diff", "--extra", "0"], 0);
    assert_eq!((&plain["given"], &plain["made"]), (&json!(1), &json!(0)));
    assert_eq!(
        project.ata(&["diff", "--extra", "5", "--ignore-stderr"], 0)["made"],
        5
    );
}

#[test]
fn a_generator_gives_more_inputs_and_its_failures_are_errors() {
    let project = Project::new();
    project.write("inputs.jsonl", "{\"args\":[\"2\"]}\n");
    project.start(&[], 0);
    project.write(
        "port/new.py",
        &RIGHT.replace("* value)", "* value + (value > 1000))"),
    );
    let missing = project.message(&["add", "python3x gen.py", "--as", "generator"]);
    assert!(missing.starts_with("generator program: "), "{missing}");

    let good = "import json, sys\nfor n in range(int(sys.argv[-1])):\n    print(json.dumps({'args': [str(n * 1000)]}))\n";
    project.write("gen.py", good);
    let saved = project.ata(&["add", "python3 gen.py", "--as", "generator"], 0);
    assert_eq!(
        (&saved["as"], &saved["next"]),
        (&json!("generator"), &json!("ata diff"))
    );
    let found = project.ata(&["diff", "--extra", "4"], 1);
    assert_eq!(
        (&found["given"], &found["generated"], &found["made"]),
        (&json!(1), &json!(4), &json!(4)),
        "{found}"
    );
    let group = &found["groups"][0];
    assert_eq!(group["example"]["generated"], true, "{group}");
    assert_eq!(group["example"]["input"], json!({"args": ["2000"]}));
    let shown = project.shown(&["diff"]);
    assert!(
        shown.starts_with(
            "Compared 1 recorded input, 100 made from it and 100 from the generator: "
        ),
        "{shown}"
    );
    assert!(
        shown.contains("{\"args\":[\"2000\"]} (from the generator)\n"),
        "{shown}"
    );
    // What a generator made is not recorded, and nothing was checked.
    let listed = project.ata(&["inputs"], 0);
    let inputs = listed["units"][0]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 1, "{listed}");
    let status = project.ata(&[], 0);
    assert_eq!(status["units"][0]["last_check"], Value::Null, "{status}");
    // Nothing of it runs then.
    assert_eq!(project.ata(&["diff", "--extra", "0"], 0)["generated"], 0);

    project.write("port/new.py", RIGHT);
    for (generator, expected) in [
        (
            "import sys\nprint('{\"args\":[]}')\nsys.exit('no data')\n",
            "exit code 1: no data",
        ),
        ("print('{\"args\":[]}\\n{\"args\":[}')\n", "inputs line 2: "),
        (
            "print('{\"args\":[]}\\n' * 6, end='')\n",
            "printed 6 inputs, more than the 5",
        ),
        ("print('x' * (5 << 20))\n", "wrote more than"),
        ("", "the inputs are empty"),
        ("import time\ntime.sleep(30)\n", "did not finish within 2 s"),
    ] {
        project.write("gen.py", generator);
        let args = ["diff", "--extra", "5", "--timeout-seconds", "2"];
        let message = project.message(&args);
        assert!(message.contains(expected), "{message}");
        assert!(
            message.contains("the generator python3 gen.py"),
            "{message}"
        );
        assert_eq!(project.last()["error"]["message"], message);
    }
}

#[test]
fn an_input_that_is_not_one_run_is_never_called_the_same() {
    let project = Project::new();
    project.start(&[], 0);
    let mut two = parse_strict(body("6", "").trim()).unwrap();
    let step = two["steps"][0].clone();
    two["steps"].as_array_mut().unwrap().push(step);
    project.add(&format!("{two}\n"));
    let report = project.ata(&["diff", "--extra", "0"], 2);
    assert_eq!(
        (&report["same"], &report["skipped"]),
        (&json!(3), &json!(1))
    );
    let next = report["next"].as_str().unwrap();
    assert!(next.contains("ata --final main"), "{next}");
}

/// Every scenario in the files below `folder`.
fn scenarios(folder: &Path, found: &mut Vec<Value>) {
    fn collect(value: &Value, found: &mut Vec<Value>) {
        match value {
            Value::Object(_) if value["scenario_id"].is_string() && value["body"].is_object() => {
                found.push(value.clone());
            }
            Value::Object(members) => members.values().for_each(|value| collect(value, found)),
            Value::Array(items) => items.iter().for_each(|value| collect(value, found)),
            _ => {}
        }
    }
    for entry in fs::read_dir(folder).unwrap() {
        let path: PathBuf = entry.unwrap().path();
        if path.is_dir() {
            scenarios(&path, found);
        } else if let Ok(text) = fs::read_to_string(&path) {
            for value in text.lines().filter_map(|line| parse_strict(line).ok()) {
                collect(&value, found);
            }
        }
    }
}

/// The arguments and the stdin of a scenario that are long enough to tell it from others.
fn texts(scenario: &Value) -> Vec<String> {
    let input = WireValue::from_json(&scenario["body"]["steps"][0]["input"]).unwrap();
    let Data::Map(members) = input.data else {
        panic!("{scenario}");
    };
    let mut found = Vec::new();
    for (_, value) in members {
        match value.data {
            Data::List(args) => found.extend(args.into_iter().filter_map(|arg| match arg.data {
                Data::String(text) => Some(text),
                _ => None,
            })),
            Data::Bytes(bytes) => found.push(String::from_utf8_lossy(&bytes).into_owned()),
            _ => {}
        }
    }
    found.retain(|text| text.len() >= 6);
    found
}

/// Whether `word` appears in `text` as a whole token (not immediately adjacent to an ASCII
/// alphanumeric character), so an unspent fuzzed integer does not false-positive inside a
/// revealed scenario's arithmetic stdout or a hex digest.
fn contains_token(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(word) {
        let start = offset + pos;
        let end = start + word.len();
        let before_alnum = start > 0 && bytes[start - 1].is_ascii_alphanumeric();
        let after_alnum = end < bytes.len() && bytes[end].is_ascii_alphanumeric();
        if !before_alnum && !after_alnum {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// A migration whose policy hides one of four inputs.
pub(super) struct Hiding {
    pub(super) project: Project,
    pool: Vec<Value>,
}

/// The inputs that no answer may show, and what a shown one holds as well.
pub(super) struct Secrets {
    /// The actual hidden pool input(s): both IDs and text values must stay absent.
    pool_hidden: Vec<Value>,
    /// Unspent sealed inputs: IDs must stay absent, and text values not overlapping visible words.
    unused: Vec<Value>,
    shown: Vec<String>,
    pub(super) visible: BTreeSet<String>,
}

const MARKED: &str = "{\"args\":[{\"vary\":\"700001\"}],\"stdin\":\"secret-1\"}\n";

impl Hiding {
    /// The first final check has not drawn the hidden one yet.
    pub(super) fn new() -> Self {
        // A manifest as ATA writes it, with a pool from which inputs can be hidden.
        let model = Project::new();
        model.start(&[], 0);
        let project = Project::new();
        project.write(
            "ata/ata-manifest.json",
            &model.read("ata/ata-manifest.json"),
        );
        let pool: Vec<_> = (0..4)
            .map(|n| {
                let body = body(&format!("70000{n}"), &format!("secret-{n}"));
                let scenario = Scenario::from_body(parse_strict(body.trim()).unwrap());
                scenario.unwrap().to_json()
            })
            .collect();
        let lines = pool.iter().map(|one| canonical_json(one).unwrap() + "\n");
        project.write("ata/inputs.jsonl", &lines.collect::<String>());
        let manifest = ["--manifest", "ata/ata-manifest.json", "--workspace", "port"];
        project.ata(&[&["start"], &manifest[..]].concat(), 0);
        // Saves the commands, and marks an input that may be hidden later.
        project.write("inputs.jsonl", MARKED);
        project.start(&[], 0);

        let mut runtime =
            ata_runtime::open(project.folder.path().into(), project.config()).unwrap();
        let policy = json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "main",
            "revision": 1,
            "hidden_count": 1,
        });
        let proposal = runtime
            .api()
            .propose_policy(ProposePolicyRequest {
                unit: "main".into(),
                policy: canonical_json(&policy).unwrap(),
                reason: "hide one".into(),
            })
            .unwrap()
            .proposal;
        runtime
            .api()
            .decide(DecideRequest {
                proposal: proposal.id.clone(),
                proposal_digest: proposal.digest(),
                approve: true,
            })
            .unwrap();
        Self { project, pool }
    }

    /// Before the first final check any recorded input can become the hidden one.
    pub(super) fn undrawn(&self) -> Secrets {
        Secrets {
            pool_hidden: self.pool.clone(),
            unused: Vec::new(),
            shown: Vec::new(),
            visible: BTreeSet::new(),
        }
    }

    /// Draw the hidden input, and store secret ones that no final check has used yet.
    pub(super) fn draw(&self) -> Secrets {
        let project = &self.project;
        project.ata(&["--final"], 0);
        project.ata(&["reproduce"], 0);
        let secrets = self.secrets();
        // The hidden one, and many that are stored but no check has used.
        assert!(
            secrets.pool_hidden.len() + secrets.unused.len() > 11,
            "{}",
            secrets.pool_hidden.len() + secrets.unused.len()
        );
        secrets
    }

    /// What is secret now: the hidden input, and the sealed ones that no check has shown.
    fn secrets(&self) -> Secrets {
        let project = &self.project;
        let agent = ata_runtime::open_agent(project.folder.path().into(), project.config());
        let unit = "main".to_owned();
        let visible = agent.unwrap().agent_inputs(UnitRequest { unit }).unwrap();
        let shown: Vec<_> = visible.scenarios.iter().map(Scenario::to_json).collect();
        let mut shown: Vec<_> = shown.iter().flat_map(texts).collect();
        // Revealed scenarios' computed outputs (`3 * v`, `3 * v + 1`) are legitimately shown by
        // `ata diff`, so an unspent fuzzed integer that happens to equal one is not a leak.
        let outputs: Vec<String> = shown
            .iter()
            .filter_map(|word| word.parse::<i128>().ok())
            .flat_map(|v| {
                [
                    v.checked_mul(3),
                    v.checked_mul(3).and_then(|n| n.checked_add(1)),
                ]
            })
            .flatten()
            .map(|n| n.to_string())
            .collect();
        shown.extend(outputs);
        let visible: BTreeSet<_> = visible
            .scenarios
            .into_iter()
            .map(|scenario| scenario.scenario_id)
            .collect();
        let is_secret = |one: &Value| !visible.contains(one["scenario_id"].as_str().unwrap());
        let mut pool_hidden = self.pool.clone();
        pool_hidden.retain(is_secret);
        assert_eq!(pool_hidden.len(), 1);
        assert_eq!(texts(&pool_hidden[0]).len(), 2);
        let mut unused = Vec::new();
        scenarios(&project.config.path().join("authority"), &mut unused);
        unused.retain(is_secret);
        Secrets {
            pool_hidden,
            unused,
            shown,
            visible,
        }
    }
}

impl Secrets {
    /// Look for every id and value as a whole. What a shown input or its output holds as well is
    /// no secret.
    pub(super) fn assert_absent(&self, answers: &[String]) {
        assert!(!self.pool_hidden.is_empty());
        for scenario in &self.pool_hidden {
            let id = scenario["scenario_id"].as_str().unwrap();
            let mut words = texts(scenario);
            words.retain(|word| !self.shown.contains(word));
            for answer in answers {
                assert!(!answer.contains(id), "{id:?} in {answer}");
                let found = words.iter().find(|word| contains_token(answer, word));
                assert!(found.is_none(), "{found:?} in {answer}");
            }
        }
        for scenario in &self.unused {
            let id = scenario["scenario_id"].as_str().unwrap();
            let mut words = texts(scenario);
            words.retain(|word| {
                !self.shown.contains(word) && !self.shown.iter().any(|s| contains_token(s, word))
            });
            for answer in answers {
                assert!(!answer.contains(id), "{id:?} in {answer}");
                let found = words.iter().find(|word| {
                    // JSON-escape so a mutated value like `700001"` does not falsely match the
                    // closing quote of visible `"700001"` in JSON output.
                    let escaped = json!(word).to_string();
                    let inner = &escaped[1..escaped.len() - 1];
                    contains_token(answer, inner)
                });
                assert!(found.is_none(), "{found:?} in {answer}");
            }
        }
    }
}

#[test]
fn hidden_and_unused_sealed_inputs_are_never_shown() {
    let hiding = Hiding::new();
    let project = &hiding.project;
    let work = || project.read(".ata/work/diff.json") + &project.read(LAST);

    // Before the first gate nobody knows which one is hidden.
    let undrawn = project.message(&["diff"]);
    assert!(undrawn.contains("ata --final main"), "{undrawn}");
    assert!(undrawn.contains("hides"), "{undrawn}");
    let secrets = hiding.undrawn();
    secrets.assert_absent(&[undrawn, project.shown(&["diff"]), work()]);
    let again = project.start(&[], 0);
    assert!(
        again["warnings"].to_string().contains("ata --final"),
        "{again}"
    );
    secrets.assert_absent(&[again.to_string(), work()]);

    let secrets = hiding.draw();
    let mark_all: String = (0..4)
        .map(|n| {
            MARKED
                .replace("700001", &format!("70000{n}"))
                .replace("secret-1", &format!("secret-{n}"))
        })
        .collect();
    for wrong in [false, true] {
        if wrong {
            project.write("port/new.py", &RIGHT.replace("* value", "* value + 1"));
        }
        let exit = i32::from(wrong);
        let report = project.ata(&["diff", "--extra", "0"], exit);
        assert_eq!(report["given"], secrets.visible.len(), "{report}");
        let text = project.shown(&["diff", "--extra", "0"]);
        secrets.assert_absent(&[report.to_string(), text, work()]);
        // Neither do the marks of inputs that the author knows.
        project.write("inputs.jsonl", &mark_all);
        let added = project.ata(&["add", "inputs.jsonl"], 0);
        assert_eq!((&added["added"], &added["known"]), (&json!(0), &json!(4)));
        secrets.assert_absent(&[added.to_string(), work()]);
        let started = project.start(&[], 0);
        secrets.assert_absent(&[started.to_string(), work()]);
        let marks = parse_strict(&project.read(".ata/work/diff.json")).unwrap();
        assert_eq!(marks["marks"].as_object().unwrap().len(), 3);
    }

    // Neither do the inputs, the final check and the status. A check that fails on the shown
    // inputs runs no secret one, so it shows nothing more.
    let listed = || -> BTreeSet<String> {
        let reply = project.ata(&["inputs"], 0);
        let inputs = reply["units"][0]["inputs"].as_array().unwrap();
        let ids = inputs
            .iter()
            .map(|one| one["scenario_id"].as_str().unwrap());
        ids.map(str::to_owned).collect()
    };
    let assert_nothing_said = |secrets: &Secrets, exit: i32| {
        for args in [&["--final"][..], &["inputs"], &[]] {
            let code = if args == ["--final"] { exit } else { 0 };
            let answer = project.ata(args, code);
            secrets.assert_absent(&[answer.to_string(), project.shown(args), work()]);
        }
    };
    assert_nothing_said(&secrets, 1);
    assert_eq!(listed(), secrets.visible);

    // One that passes shows the secret batch that it ran, and nothing else.
    project.write("port/new.py", RIGHT);
    let report = project.ata(&["--final"], 0);
    let event = &report["units"][0]["event"];
    let digest = event["revealed_digest"].as_str().unwrap();
    let hex = digest.strip_prefix("sha256:").unwrap();
    let batch = parse_strict(&project.read(&format!(".ata/objects/{hex}"))).unwrap();
    let entries = batch["entries"].as_array().unwrap();
    let revealed: BTreeSet<String> = entries
        .iter()
        .map(|entry| {
            entry["scenario"]["scenario_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert!(!revealed.is_empty());
    assert!(revealed.is_disjoint(&secrets.visible), "{report}");
    let shown = &secrets.visible | &revealed;
    assert_eq!(listed(), shown);
    let after = hiding.secrets();
    assert_eq!(after.visible, shown);
    assert_nothing_said(&after, 0);
}

#[test]
fn inputs_can_come_from_stdin() {
    use std::io::Write as _;

    let project = Project::new();
    project.start(&[], 0);
    let mut command: Command = project.command(&["add", "-"]);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"args\":[\"8\"]}\n").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let shown = String::from_utf8(output.stdout).unwrap();
    assert_eq!(shown, "Recorded 1 new input for main\nNext: ata diff\n");
}

#[test]
fn diff_opens_proposal_when_saved_folder_or_pattern_sees_a_new_path() {
    let project = Project::new();
    fs::create_dir(project.path("logs")).unwrap();
    let base_old = project.read("src/old.py");
    let old = format!(
        "import os\nos.makedirs('logs', exist_ok=True)\nopen('logs/first.log', 'w').write('a')\nopen('first.json', 'w').write('{{\"a\":1}}')\n{base_old}"
    );
    let new_initial = format!(
        "from pathlib import Path\nPath('logs').mkdir(exist_ok=True)\nPath('logs/first.log').write_text('a')\nPath('first.json').write_text('{{\"a\":1}}')\n{RIGHT}"
    );
    project.write("src/old.py", &old);
    project.write("port/new.py", &new_initial);

    let start = project.start(
        &[
            "--ignore-file",
            "logs",
            "--read-with",
            "*.json=python3 -m json.tool {}",
        ],
        0,
    );
    let initial = &start["proposals"][0];
    let p1 = initial["proposal"].as_str().unwrap();
    assert_eq!(initial["opened"], true, "{start}");
    assert_eq!(
        initial["paths"],
        json!([
            "end:$.changed_files{\"first.json\"}",
            "end:$.changed_files{\"logs/first.log\"}",
        ]),
        "{start}"
    );
    project.decide(p1, true);

    // Before any new file appears, ata diff opens no proposal.
    let clean = project.ata(&["diff", "--extra", "0"], 0);
    assert!(clean.get("proposals").is_none(), "{clean}");

    // CLI-only --ignore-file on ata diff is NOT saved and opens no proposal.
    let new_with_extra = format!(
        "{new_initial}open('logs/second.log', 'w').write('b')\nopen('second.json', 'w').write('{{ \"b\":2}}')\nopen('cli_only.log', 'w').write('c')\n"
    );
    project.write("port/new.py", &new_with_extra);
    let after = project.ata(
        &["diff", "--extra", "0", "--ignore-file", "cli_only.log"],
        1,
    );
    let proposals = after["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1, "{after}");
    let p2 = proposals[0]["proposal"].as_str().unwrap();
    assert_ne!(p2, p1);
    assert_eq!(proposals[0]["opened"], true, "{after}");
    assert_eq!(
        proposals[0]["paths"],
        json!([
            "end:$.changed_files{\"logs/second.log\"}",
            "end:$.changed_files{\"second.json\"}",
        ]),
        "{after}"
    );
    let notes = after["notes"].to_string();
    assert!(notes.contains("logs/second.log"), "{notes}");
    assert!(notes.contains("second.json"), "{notes}");
    assert!(!notes.contains("cli_only.log"), "{notes}");
    assert!(notes.contains(p2), "{notes}");

    // Running ata diff again does not open a duplicate proposal.
    let again = project.ata(
        &["diff", "--extra", "0", "--ignore-file", "cli_only.log"],
        1,
    );
    assert!(again.get("proposals").is_none(), "{again}");

    // Approving p2 preserves p1's rules (rev 2) and excludes the newly seen files too.
    project.decide(p2, true);
    project.write(
        "port/new.py",
        &format!("{new_initial}open('logs/second.log', 'w').write('b')\nopen('second.json', 'w').write('{{ \"b\":2}}')\n"),
    );
    let gate = project.ata(&["--final"], 0);
    assert_eq!(gate["units"][0]["event"]["passed"], true, "{gate}");
}

#[test]
fn file_based_cli_inputs_work_across_start_add_diff_and_final() {
    let project = Project::new();
    let old = r#"import sys

cmd, path = sys.argv[1], sys.argv[2]
if cmd != "eval":
    raise SystemExit("unknown command")
with open(path, "r", encoding="utf-8", errors="replace") as handle:
    lines = [line.strip() for line in handle if line.strip()]
for line in lines:
    print(line.upper())
"#;
    let right_new = r#"from pathlib import Path
from sys import argv, stderr, exit

def evaluate(verb, target_file):
    if verb != "eval":
        print("unknown command", file=stderr)
        return 1
    content = Path(target_file).read_bytes().decode("utf-8", errors="replace")
    normalized = content.replace("\r\n", "\n").replace("\r", "\n")
    for entry in normalized.split("\n"):
        cleaned = entry.strip()
        if cleaned:
            print(cleaned.upper())
    return 0

exit(evaluate(argv[1], argv[2]))
"#;
    let buggy = right_new.replace(
        "print(cleaned.upper())",
        "print('ALLOW-BUG' if cleaned.startswith('deny') else cleaned.upper())",
    );
    project.write("src/old.py", old);
    project.write("port/new.py", right_new);
    project.write(
        "inputs.jsonl",
        "{\"args\":[\"eval\",\"rules.txt\"],\"files\":{\"rules.txt\":\"allow 10.0.0.0/8\\n\"}}\n",
    );

    let start = [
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
    let started = project.ata(&start, 0);
    assert_eq!(started["recording"]["recorded"][0]["unit"], "main");

    let added = project.add(
        "{\"args\":[\"eval\",\"extra.txt\"],\"files\":{\"extra.txt\":\"deny 192.168.0.0/16\\n\"}}\n",
    );
    assert_eq!(added["added"], 1, "{added}");

    // Matching new program has no differences and no false changed_files noise on input files.
    let clean = project.ata(&["diff"], 0);
    assert_eq!(clean["given"], 2, "{clean}");
    assert_eq!(clean["different"], 0, "{clean}");
    assert!(clean["made"].as_u64().unwrap() > 0, "{clean}");

    // Buggy new program fails in stdout only (not files) on the staged input file.
    project.write("port/new.py", &buggy);
    let caught = project.ata(&["diff"], 1);
    let groups = caught["groups"].as_array().unwrap();
    assert!(!groups.is_empty(), "{caught}");
    for group in groups {
        assert_eq!(group["differs"], json!(["stdout"]), "{group}");
    }

    // Restored new program passes `ata --final` end-to-end.
    project.write("port/new.py", right_new);
    let final_check = project.ata(&["--final"], 0);
    assert_eq!(final_check["end_state"], "done", "{final_check}");
    assert_eq!(
        final_check["units"][0]["event"]["passed"], true,
        "{final_check}"
    );
}
