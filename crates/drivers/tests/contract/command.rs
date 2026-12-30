//! Programs of the `command` driver run in copies of the files that the manifest names
//! (data-model §2.7).

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead as _, BufReader, Cursor, Write as _},
    path::Path,
    process::{Child, Command, Stdio},
    time::SystemTime,
};

use ata_drivers::builtin::command::serve;
use ata_types::{
    json::{
        parse_strict,
        serde_json::{Map, Value as Json, json},
    },
    scenario::Scenario,
    value::{Data, Value},
};
use tempfile::TempDir;

use crate::lines;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;

const BATCH: &str = "ata-driver-batch/0";
const SEQUENCE: &str = "ata-driver-sequence/0";

/// Does what its first argument says in the folder it runs in.
const PROGRAM: &str = r#"#!/usr/bin/env python3
import json, os, shutil, sys, time
action, *args = sys.argv[1:]
if action == "tree":
    # Everything that a program can see, in the order in which the system lists it.
    for folder, folders, files in os.walk("."):
        for name in folders + files:
            path = os.path.join(folder, name)
            stat = os.lstat(path)
            # Folders and links are as old as the copy.
            is_file = os.path.isfile(path) and not os.path.islink(path)
            modified = stat.st_mtime_ns if is_file else None
            content = open(path, "rb").read() if os.path.isfile(path) else b""
            link = os.readlink(path) if os.path.islink(path) else ""
            path = path.replace(os.sep, "/")
            print(path, oct(stat.st_mode), modified, content, link)
    print(sorted(os.listdir("..")))
elif action == "read":
    sys.stdout.write(open(args[0]).read())
elif action == "write":
    open(args[0], "w").write(args[1])
elif action == "env":
    print([os.environ.get(name) for name in args])
elif action == "where":
    # Next to it, only the start of the name is the same.
    print(os.getcwd(), os.getcwd() + "/x", os.getcwd() + "-old", sep="\n")
    open("where.txt", "w").write(f"in {os.getcwd()}.\n")
elif action == "break":
    os.remove("tool.py")
    if args[0] == "folder":
        os.mkdir("tool.py")
    elif args[0] == "text":
        # Nobody may run a new file.
        open("tool.py", "w").write("text")
elif action == "act":
    # The actions of the conformance vectors.
    for act in json.loads(args[0]):
        if "remove" in act:
            path = act["remove"]
            if os.path.isdir(path) and not os.path.islink(path):
                shutil.rmtree(path)
            else:
                os.remove(path)
            continue
        path = act.get("write") or act.get("link") or act["folder"]
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
        if "write" in act:
            open(path, "wb").write(act["text"].encode())
        elif "link" in act:
            os.symlink(act["to"], path)
        else:
            os.mkdir(path)
elif action == "python":
    exec(args[0])
elif action == "fail":
    sys.path.insert(0, os.path.join(os.getcwd(), "data"))
    import broken
elif action in ("spoil", "spoil-and-hang"):
    with open("data/a.txt", "w") as file:
        file.write("A")
    os.remove("data/b.txt")
    os.remove("data/deep/c.txt")
    os.rmdir("data/deep")
    open("data/deep", "w").write("a file now")
    os.remove("data/d.txt")
    os.symlink(args[0], "data/d.txt")
    os.chmod("data/e.txt", 0o600)
    os.remove("data/link")
    os.symlink(args[0], "data/link")
    os.makedirs("new/deep")
    open("new/deep/x", "w").write("x")
    open("../beside", "w").write("x")
    if len(args) > 1:
        os.chmod("data", 0o500)
    if action == "spoil-and-hang":
        time.sleep(30)
"#;

/// A project whose folder `data` and program `tool.py` are bound.
struct Project(TempDir);

impl Project {
    fn new() -> Self {
        let project = Self(tempfile::tempdir().unwrap());
        for (path, content) in [
            ("tool.py", PROGRAM),
            ("data/a.txt", "a"),
            ("data/b.txt", "b"),
            ("data/d.txt", "d"),
            ("data/e.txt", "e"),
            ("data/deep/c.txt", "c"),
            ("data/broken.py", "raise ValueError('broken')\n"),
            ("data/deep/cache/x", "x"),
            ("data/.git/x", "x"),
            ("data/deep/.ata/x", "x"),
            ("outside.txt", "outside"),
        ] {
            let path = project.path(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt as _, symlink};
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(project.path("tool.py"), mode).unwrap();
            symlink("a.txt", project.path("data/link")).unwrap();
        }
        project
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        self.0.path().join(path)
    }

    fn text(&self, path: &str) -> String {
        self.path(path).to_str().unwrap().to_owned()
    }

    /// The parameters of `initialize`, with the usual files and `extra` slots.
    fn initialize(&self, protocol: &str, extra: Json) -> Json {
        let mut slots = json!({
            "program": ["python3", "tool.py"],
            "run_files": {"tool.py": {"original_file": "tool"}, "data": {"shared_file": "data"}},
        });
        for (key, value) in extra.as_object().unwrap() {
            slots[key] = value.clone();
        }
        json!({
            "protocols": [protocol],
            "side": "original",
            "root": self.text(""),
            "slots": slots,
            "bindings": {
                "files": {"note": self.text("outside.txt")},
                "lock_files": {},
                "artifacts": {"built": self.text("data/deep")},
                "original_files": {"tool": self.text("tool.py")},
                "shared_files": {"data": self.text("data"), "gone": self.text("gone")},
                "ignored_names": ["cache"],
            },
        })
    }

    /// The reply to `execute` for the scenarios in a session of their own.
    fn execute(&self, slots: Json, scenarios: &[Scenario]) -> Json {
        let scenarios: Vec<_> = scenarios.iter().map(Scenario::to_json).collect();
        let replies = talk(&[
            ("initialize", self.initialize(BATCH, slots)),
            ("execute", json!({"scenarios": scenarios})),
        ]);
        let [_, executed] = &replies[..] else {
            panic!("{replies:?}");
        };
        assert!(executed.get("error").is_none(), "{executed}");
        executed["result"].clone()
    }

    fn refusal(&self, params: Json) -> String {
        let reply = &talk(&[("initialize", params)])[0];
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        reply["error"]["message"].as_str().unwrap().to_owned()
    }

    /// Everything that a driver must not change.
    fn state(&self) -> BTreeMap<String, (Vec<u8>, SystemTime, fs::Permissions)> {
        let mut state = BTreeMap::new();
        let mut folders = vec![self.0.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let content = if metadata.is_dir() {
                    folders.push(path.clone());
                    Vec::new()
                } else if metadata.is_symlink() {
                    let target = fs::read_link(&path).unwrap();
                    target.to_str().unwrap().into()
                } else {
                    fs::read(&path).unwrap()
                };
                let modified = metadata.modified().unwrap();
                let entry = (content, modified, metadata.permissions());
                state.insert(path.to_str().unwrap().to_owned(), entry);
            }
        }
        state
    }
}

/// The replies of one driver session.
fn talk(requests: &[(&str, Json)]) -> Vec<Json> {
    let mut output = Vec::new();
    serve(Cursor::new(lines(requests)), &mut output).unwrap();
    let lines = std::str::from_utf8(&output).unwrap().lines();
    lines.map(|line| parse_strict(line).unwrap()).collect()
}

fn run(args: &[&str]) -> Json {
    json!({"action": "run", "input": {"$map": [["args", args]]}})
}

/// A scenario that runs the program once for each list of arguments and is looked at at its end.
fn scenario(steps: &[&[&str]]) -> Scenario {
    let end = json!({
        "after_step": steps.len() - 1,
        "components": ["stdout", "stderr", "exit_code", "files"],
    });
    let steps: Vec<_> = steps.iter().map(|args| run(args)).collect();
    Scenario::from_body(json!({"steps": steps, "points": {"end": end}})).unwrap()
}

/// What was seen at the end of a scenario.
fn seen<'a>(reply: &'a Json, scenario: &Scenario) -> &'a Json {
    let mut records = reply["observations"].as_array().unwrap().iter();
    let id = scenario.scenario_id.as_str();
    let record = records.find(|record| record["scenario_id"] == id);
    &record.unwrap_or_else(|| panic!("{reply}"))["observation"]
}

fn text(bytes: &Json) -> String {
    match Value::from_json(bytes).unwrap().data {
        Data::Bytes(bytes) => String::from_utf8(bytes).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// The standard output of a program that did not fail.
fn stdout(reply: &Json, scenario: &Scenario) -> String {
    let seen = seen(reply, scenario);
    assert_eq!(seen["exit_code"], 0, "{}", text(&seen["stderr"]));
    text(&seen["stdout"])
}

/// `args` with a last argument that makes the scenario another one.
fn numbered(action: &str, number: &str) -> Scenario {
    scenario(&[&[action, number]])
}

#[test]
fn a_program_finds_the_named_files_and_nothing_else() {
    let project = Project::new();
    let run_files = json!({
        "tool.py": {"original_file": "tool"},
        "in/data": {"shared_file": "data"},
        "in/note.txt": {"file": "note"},
        "built": {"artifact": "built"},
    });
    let (read, tree) = (
        scenario(&[&["read", "in/data/deep/c.txt"]]),
        scenario(&[&["tree"]]),
    );
    let reply = project.execute(
        json!({"run_files": run_files}),
        &[read.clone(), tree.clone()],
    );
    assert_eq!(stdout(&reply, &read), "c");
    let shown = stdout(&reply, &tree);
    let mut paths: Vec<_> = shown
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.strip_prefix("./"))
        .filter(|path| !path.ends_with("link"))
        .collect();
    paths.sort_unstable();
    let expected = [
        "built",
        "built/c.txt",
        "in",
        "in/data",
        "in/data/a.txt",
        "in/data/b.txt",
        "in/data/broken.py",
        "in/data/d.txt",
        "in/data/deep",
        "in/data/deep/c.txt",
        "in/data/e.txt",
        "in/note.txt",
        "tool.py",
    ];
    assert_eq!(paths, expected);
    // An empty list is a folder without files, not a missing slot.
    let slots = json!({"program": ["python3", "-c", "import os; print(os.listdir(), os.getcwd())"], "run_files": {}});
    let empty = numbered("ignored", "");
    let reply = project.execute(slots, std::slice::from_ref(&empty));
    assert_eq!(stdout(&reply, &empty).trim(), "[] /run-directory");
}

#[cfg(unix)]
#[test]
fn a_script_of_the_run_directory_starts_with_the_passed_variables() {
    let project = Project::new();
    let env = scenario(&[&[
        "env",
        "PATH",
        "ATA_TEST_NOT_SET",
        "CARGO_MANIFEST_DIR",
        "SET",
    ]]);
    assert!(env::var_os("CARGO_MANIFEST_DIR").is_some());
    let reply = project.execute(
        json!({
            "program": [{"run_file": "tool.py"}],
            "pass_env": ["PATH", "ATA_TEST_NOT_SET"],
            "env": {"SET": "by env"},
        }),
        std::slice::from_ref(&env),
    );
    let path = env::var("PATH").unwrap();
    let expected = format!("['{path}', None, None, 'by env']\n");
    assert_eq!(stdout(&reply, &env), expected);

    // A step sets a passed variable as well.
    let body = json!({
        "steps": [{"action": "run", "input": {"$map": [
            ["args", ["env", "CARGO_PKG_NAME"]],
            ["env", {"$map": [["CARGO_PKG_NAME", "step"]]}],
        ]}}],
        "points": {"end": {"after_step": 0, "components": ["stdout", "stderr", "exit_code"]}},
    });
    let step = Scenario::from_body(body).unwrap();
    let plain = scenario(&[&["env", "CARGO_PKG_NAME"]]);
    let reply = project.execute(
        json!({"pass_env": ["CARGO_PKG_NAME"]}),
        &[step.clone(), plain.clone()],
    );
    assert_eq!(stdout(&reply, &step), "['step']\n");
    assert_eq!(stdout(&reply, &plain), "['ata-drivers']\n");
}

#[cfg(unix)]
#[test]
fn a_scenario_sees_nothing_of_the_one_before() {
    let project = Project::new();
    let before = project.state();
    let outside = project.text("outside.txt");
    let trees = ["1", "2", "3", "4"].map(|number| numbered("tree", number));
    // The second one cannot be put back and needs a new copy.
    let spoil = scenario(&[&["spoil", &outside]]);
    let lock = scenario(&[&["spoil", &outside, "lock"]]);
    let hang = scenario(&[&["spoil-and-hang", &outside]]);
    let scenarios = [
        trees[0].clone(),
        spoil.clone(),
        trees[1].clone(),
        lock.clone(),
        trees[2].clone(),
        hang.clone(),
        trees[3].clone(),
    ];
    // Long enough for a slow machine to change the files before.
    let reply = project.execute(json!({"timeout_seconds": 3}), &scenarios);
    stdout(&reply, &spoil);
    stdout(&reply, &lock);
    let failures = reply["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{reply}");
    assert_eq!(failures[0]["scenario_id"], hang.scenario_id.as_str());
    let first = stdout(&reply, &trees[0]);
    assert!(first.ends_with("['run-directory']\n"), "{first}");
    assert!(first.contains("/run-directory/data/a.txt"), "{first}");
    for tree in &trees[1..] {
        assert_eq!(stdout(&reply, tree), first);
    }
    assert_eq!(project.state(), before);
}

#[test]
fn the_steps_of_a_scenario_share_the_directory() {
    let project = Project::new();
    let before = project.state();
    let steps: &[&[&str]] = &[&["write", "data/a.txt", "new"], &["read", "data/a.txt"]];
    let (both, alone) = (scenario(steps), scenario(&steps[1..]));
    let reply = project.execute(json!({}), &[both.clone(), alone.clone()]);
    assert_eq!(stdout(&reply, &both), "new");
    assert_eq!(stdout(&reply, &alone), "a");

    let step = |scenario: &Scenario, index: usize, step: &[&str]| {
        let id = &scenario.scenario_id;
        let points = json!({"end": ["stdout"]});
        let params =
            json!({"scenario_id": id, "index": index, "step": run(step), "points": points});
        ("step", params)
    };
    let begin = |scenario: &Scenario, count: usize| {
        let id = &scenario.scenario_id;
        ("begin", json!({"scenario_id": id, "step_count": count}))
    };
    let replies = talk(&[
        ("initialize", project.initialize(SEQUENCE, json!({}))),
        begin(&both, 2),
        step(&both, 0, steps[0]),
        step(&both, 1, steps[1]),
        begin(&alone, 1),
        step(&alone, 0, steps[1]),
    ]);
    let shown = |index: usize| {
        let result = &replies[index]["result"]["observations"][0]["observation"];
        text(&result["stdout"])
    };
    assert_eq!((shown(3), shown(5)), ("new".into(), "a".into()));
    assert_eq!(project.state(), before);
}

#[test]
fn the_path_of_the_run_directory_is_not_shown() {
    let project = Project::new();
    let (place, fail) = (scenario(&[&["where"]]), scenario(&[&["fail"]]));
    let slots = json!({"output_files": ["where.txt"]});
    let reply = project.execute(slots, &[place.clone(), fail.clone()]);
    let shown = stdout(&reply, &place);
    let lines: Vec<_> = shown.lines().collect();
    assert_eq!(lines[..2], ["/run-directory", "/run-directory/x"]);
    assert!(lines[2].len() > "/run-directory-old".len(), "{shown}");
    assert!(lines[2].ends_with("run-directory-old"), "{shown}");
    let file = &seen(&reply, &place)["files"]["$map"][0];
    assert_eq!(file[0], "where.txt");
    assert_eq!(text(&file[1]), "in /run-directory.\n");
    let trace = text(&seen(&reply, &fail)["stderr"]);
    let broken = Path::new("data").join("broken.py");
    let line = format!(
        "File \"/run-directory{}{}\", line 1",
        std::path::MAIN_SEPARATOR,
        broken.display()
    );
    assert!(trace.contains(&line), "{trace}");
    let temporary = env::temp_dir().canonicalize().unwrap();
    assert!(!trace.contains(temporary.to_str().unwrap()), "{trace}");

    // Without `run_files`, the bytes stay as they are.
    let slots = json!({"program": ["python3", "-c", "import os; print(os.getcwd())"]});
    let mut params = project.initialize(BATCH, slots);
    params["slots"].as_object_mut().unwrap().remove("run_files");
    let execute = json!({"scenarios": [place.to_json()]});
    let replies = talk(&[("initialize", params), ("execute", execute)]);
    let shown = stdout(&replies[1]["result"], &place);
    assert!(Path::new(shown.trim()).is_absolute() && !shown.contains("run-directory"));
}

#[test]
fn a_configuration_that_cannot_work_is_refused() {
    let project = Project::new();
    let shared = json!({"shared_file": "data"});
    for (slots, detail) in [
        (json!({"run_files": []}), "must be an object"),
        (json!({"run_files": {"a": "data"}}), "must be {"),
        (json!({"run_files": {"a": {"lock_file": "x"}}}), "must be {"),
        (
            json!({"run_files": {"a": {"shared_file": "data", "file": "note"}}}),
            "must be {",
        ),
        (
            json!({"run_files": {"a": {"shared_file": "tool"}}}),
            "unknown shared_file binding \"tool\"",
        ),
        (
            json!({"run_files": {"a": {"original_file": "data"}}}),
            "unknown original_file binding \"data\"",
        ),
        (
            json!({"run_files": {"a": {"shared_file": "gone"}}}),
            "run_files \"a\"",
        ),
        (json!({"run_files": {"../a": shared}}), "portable"),
        (json!({"run_files": {"/a": shared}}), "portable"),
        (json!({"run_files": {".": shared}}), "portable"),
        (json!({"run_files": {"": shared}}), "portable"),
        (
            json!({"run_files": {"a": shared, "a-b": shared, "a/b/c": shared}}),
            "overlap",
        ),
        (
            json!({"program": [{"run_file": "data"}]}),
            "not a regular file",
        ),
        (
            json!({"program": [{"run_file": "data/no"}]}),
            "does not exist",
        ),
        (
            json!({"program": [{"run_file": "other"}]}),
            "does not exist",
        ),
        (
            json!({"program": [{"run_file": "data/deep/cache/x"}]}),
            "does not exist",
        ),
        (json!({"program": [{"run_file": "../tool.py"}]}), "portable"),
        (
            json!({"program": ["python3", {"run_file": "tool.py"}]}),
            "only the first",
        ),
        (json!({"pass_env": "PATH"}), "array"),
        (json!({"pass_env": [1]}), "array"),
        (json!({"pass_env": ["PATH", "PATH"]}), "more than once"),
        (json!({"pass_env": [""]}), "invalid environment"),
        (json!({"pass_env": ["A=B"]}), "invalid environment"),
        (json!({"pass_env": ["A\0"]}), "invalid environment"),
        (json!({"pass_env": ["ATA_AUTHORITY_DIR"]}), "ATA keeps"),
        (json!({"pass_env": ["XDG_DATA_HOME"]}), "ATA keeps"),
        (
            json!({"pass_env": ["LANG"], "env": {"LANG": "C"}}),
            "both pass_env and env",
        ),
        (json!({"memory_mb": -1}), "memory_mb"),
        (json!({"memory_mb": 1.5}), "memory_mb"),
        (json!({"memory_mb": "64"}), "memory_mb"),
        (json!({"memory_mb": true}), "memory_mb"),
        (json!({"memory_mb": null}), "memory_mb"),
        (json!({"memory_mb": 9_007_199_254_740_992_u64}), "memory_mb"),
    ] {
        let message = project.refusal(project.initialize(BATCH, slots.clone()));
        assert!(message.contains(detail), "{slots}: {message}");
    }
    let bat = project.path("data/run.bat");
    fs::write(bat, "").unwrap();
    let slots = json!({"program": [{"run_file": "data/run.bat"}]});
    let message = project.refusal(project.initialize(BATCH, slots));
    let expected = if cfg!(windows) { ".exe" } else { "batch files" };
    assert!(message.contains(expected), "{message}");

    // Windows does not tell variables apart by the case of their names.
    let slots = json!({"pass_env": ["lang"], "env": {"LANG": "C"}});
    let reply = &talk(&[("initialize", project.initialize(BATCH, slots))])[0];
    assert_eq!(reply.get("error").is_some(), cfg!(windows), "{reply}");

    for (member, value, detail) in [
        ("extra_files", json!({}), "bindings must be"),
        ("ignored_names", json!("cache"), "ignored_names"),
        ("ignored_names", json!([1]), "ignored_names"),
        ("shared_files", json!([]), "must be an object"),
        (
            "original_files",
            json!({"tool": "tool.py"}),
            "absolute path",
        ),
    ] {
        let mut params = project.initialize(BATCH, json!({}));
        params["bindings"][member] = value;
        let message = project.refusal(params);
        assert!(message.contains(detail), "{member}: {message}");
    }
}

#[cfg(unix)]
#[test]
fn a_program_that_breaks_itself_fails_only_its_scenario() {
    let project = Project::new();
    let slots = json!({"program": [{"run_file": "tool.py"}], "pass_env": ["PATH"]});
    let read = ["read", "data/a.txt"];
    let broken = ["gone", "folder", "text"].map(|how| scenario(&[&["break", how], &read]));
    let after = scenario(&[&read]);
    let mut scenarios = broken.to_vec();
    scenarios.push(after.clone());
    let reply = project.execute(slots.clone(), &scenarios);
    assert_eq!(stdout(&reply, &after), "a");
    let failures = reply["failures"].as_array().unwrap();
    assert_eq!(failures.len(), broken.len(), "{reply}");
    for (failure, scenario) in failures.iter().zip(&broken) {
        assert_eq!(failure["scenario_id"], scenario.scenario_id.as_str());
        let reason = failure["reason"].as_str().unwrap();
        assert!(reason.starts_with("cannot run tool.py: "), "{reason}");
    }

    let id = &broken[0].scenario_id;
    let step = |index: usize, args: &[&str]| {
        let step = json!({"scenario_id": id, "index": index, "step": run(args), "points": {}});
        ("step", step)
    };
    let begin = ("begin", json!({"scenario_id": id, "step_count": 2}));
    let replies = talk(&[
        ("initialize", project.initialize(SEQUENCE, slots)),
        begin.clone(),
        step(0, &["break", "gone"]),
        step(1, &read),
        begin,
        step(0, &read),
    ]);
    let reason = replies[3]["result"]["failure"]["reason"].as_str();
    assert!(reason.unwrap().starts_with("cannot run tool.py: "));
    assert_eq!(replies[5]["result"], json!({"observations": []}));

    // What cannot start in the first step can never start.
    let slots = json!({"program": [{"run_file": "data/a.txt"}]});
    let execute = json!({"scenarios": [after.to_json()]});
    let initialize = project.initialize(BATCH, slots);
    let replies = talk(&[("initialize", initialize), ("execute", execute)]);
    assert_eq!(replies[1]["error"]["code"], -32001, "{}", replies[1]);
}

/// A scenario whose changed files are seen after every step.
fn watched(steps: &[&[&str]]) -> Scenario {
    let points: Map<String, Json> = (0..steps.len())
        .map(|step| {
            let point = json!({"after_step": step, "components": ["exit_code", "changed_files"]});
            (format!("after-{step}"), point)
        })
        .collect();
    let steps: Vec<_> = steps.iter().map(|args| run(args)).collect();
    Scenario::from_body(json!({"steps": steps, "points": points})).unwrap()
}

/// The changed files after every step of a scenario whose programs did not fail.
fn changes(reply: &Json, scenario: &Scenario) -> Vec<Json> {
    let records = reply["observations"].as_array().unwrap().iter();
    let records = records.filter(|record| record["scenario_id"] == scenario.scenario_id.as_str());
    let seen: Vec<_> = records
        .map(|record| {
            assert_eq!(record["observation"]["exit_code"], 0, "{reply}");
            record["observation"]["changed_files"].clone()
        })
        .collect();
    assert!(!seen.is_empty(), "{reply}");
    seen
}

#[test]
fn changed_files_match_the_conformance_vectors() {
    let vectors = include_str!("../../../../conformance/command/cases.json");
    let vectors = parse_strict(vectors).unwrap();
    for case in vectors["changes"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        // Only some Windows accounts may make links.
        if cfg!(windows) && case.to_string().contains("\"link\"") {
            continue;
        }
        let project = Project::new();
        let (mut run_files, mut shared) = (Map::new(), Map::new());
        for (path, node) in case["start"].as_object().unwrap() {
            let bound = path.split('/').next().unwrap();
            let there = project.path("start").join(path);
            if node.get("folder").is_some() {
                fs::create_dir_all(there).unwrap();
            } else {
                fs::create_dir_all(there.parent().unwrap()).unwrap();
                match node["link"].as_str() {
                    #[cfg(unix)]
                    Some(link) => std::os::unix::fs::symlink(link, there).unwrap(),
                    _ => fs::write(there, node["text"].as_str().unwrap()).unwrap(),
                }
            }
            if !run_files.contains_key(bound) {
                let key = format!("start-{}", shared.len());
                shared.insert(key.clone(), json!(project.text(&format!("start/{bound}"))));
                run_files.insert(bound.to_owned(), json!({"shared_file": key}));
            }
        }
        let actions = case["steps"].as_array().unwrap().iter();
        let actions: Vec<_> = actions.map(Json::to_string).collect();
        let steps: Vec<_> = actions.iter().map(|step| ["act", step]).collect();
        let steps: Vec<_> = steps.iter().map(|step| &step[..]).collect();
        let scenario = watched(&steps);
        // The last one starts with a copy that was put back.
        let other = watched(&[&["act", "[]"]]);
        let slots = json!({
            "program": ["python3", "-c", PROGRAM],
            "run_files": run_files,
        });
        let mut params = project.initialize(BATCH, slots);
        params["bindings"]["shared_files"] = Json::Object(shared);
        params["bindings"]["ignored_names"] = case["ignored_names"].clone();
        let scenarios = json!({"scenarios": [scenario.to_json(), other.to_json()]});
        let replies = talk(&[("initialize", params), ("execute", scenarios)]);
        let reply = &replies[1]["result"];
        let expected = case["changed_files"].as_array().unwrap();
        assert_eq!(&changes(reply, &scenario), expected, "{name}");
        assert_eq!(changes(reply, &other), [json!({"$map": []})], "{name}");
    }
}

#[test]
fn changed_files_are_seen_without_run_files_and_in_a_sequence() {
    let project = Project::new();
    let steps: &[&[&str]] = &[
        &["act", r#"[{"write": "out/a.txt", "text": "a"}]"#],
        &["act", r#"[{"remove": "out/a.txt"}]"#],
    ];
    let expected = [
        json!({"$map": [["out/a.txt", {"$bytes": "YQ=="}]]}),
        json!({"$map": [["out", {"$map": [["folder", true]]}]]}),
    ];
    let scenario = watched(steps);
    let mut params = project.initialize(BATCH, json!({"program": ["python3", "-c", PROGRAM]}));
    params["slots"].as_object_mut().unwrap().remove("run_files");
    let execute = json!({"scenarios": [scenario.to_json()]});
    let replies = talk(&[("initialize", params), ("execute", execute)]);
    assert_eq!(changes(&replies[1]["result"], &scenario), expected);

    let id = &scenario.scenario_id;
    let step = |index: usize| {
        let points = json!({"seen": ["changed_files"]});
        let step = run(steps[index]);
        let params = json!({"scenario_id": id, "index": index, "step": step, "points": points});
        ("step", params)
    };
    let replies = talk(&[
        ("initialize", project.initialize(SEQUENCE, json!({}))),
        ("begin", json!({"scenario_id": id, "step_count": 2})),
        step(0),
        step(1),
    ]);
    let seen = |index: usize| {
        let observations = &replies[index]["result"]["observations"];
        observations[0]["observation"]["changed_files"].clone()
    };
    assert_eq!([seen(2), seen(3)], expected);
}

#[test]
fn changes_of_time_or_beside_the_run_directory_do_not_count() {
    let project = Project::new();
    let before = project.state();
    let touched = watched(&[&[
        "python",
        "os.utime('data/a.txt', (0, 0)); os.chmod('data/b.txt', 0o600); open('../beside', 'w')",
    ]]);
    let reply = project.execute(json!({}), std::slice::from_ref(&touched));
    assert_eq!(changes(&reply, &touched), [json!({"$map": []})]);
    assert_eq!(project.state(), before);
}

#[cfg(unix)]
#[test]
fn a_program_can_remove_the_directory_it_runs_in() {
    let project = Project::new();
    let remove = watched(&[&["python", "shutil.rmtree(os.getcwd())"]]);
    let run_files = json!({"run_files": {"tool.py": {"original_file": "tool"}}});
    let reply = project.execute(run_files, std::slice::from_ref(&remove));
    let gone = json!({"$map": [["tool.py", null]]});
    assert_eq!(changes(&reply, &remove), [gone]);

    let mut params = project.initialize(BATCH, json!({"program": ["python3", "-c", PROGRAM]}));
    params["slots"].as_object_mut().unwrap().remove("run_files");
    let execute = json!({"scenarios": [remove.to_json()]});
    let replies = talk(&[("initialize", params), ("execute", execute)]);
    let seen = changes(&replies[1]["result"], &remove);
    assert_eq!(seen, [json!({"$map": []})]);
}

#[cfg(unix)]
#[test]
fn the_path_of_the_run_directory_is_not_shown_in_changed_files() {
    let project = Project::new();
    let place = watched(&[&[
        "python",
        "here = os.getcwd(); open('where', 'w').write(here + '/x'); os.symlink(here + '/data', 'link')",
    ]]);
    let reply = project.execute(json!({}), std::slice::from_ref(&place));
    let expected = json!({"$map": [
        ["link", {"$map": [["link", "/run-directory/data"]]}],
        ["where", {"$bytes": "L3J1bi1kaXJlY3RvcnkveA=="}],
    ]});
    assert_eq!(changes(&reply, &place), [expected]);
}

#[test]
fn changes_that_cannot_be_reported_fail_only_their_scenario() {
    let project = Project::new();
    let mut cases = vec![(
        "[open(name, 'wb').write(b'x' * (5 << 19)) for name in 'ab']",
        "too large",
    )];
    if cfg!(unix) {
        cases.push(("os.mkfifo('pipe')", "neither a file, a folder nor a link"));
        cases.push(("os.symlink(b'\\xff', 'link')", "is not UTF-8"));
    }
    // Other systems refuse such a name.
    if cfg!(target_os = "linux") {
        cases.push(("open(b'\\xff', 'w')", "is not UTF-8"));
    }
    // Nothing is locked for the superuser.
    #[cfg(unix)]
    if fs::metadata(project.path("tool.py")).unwrap().uid() != 0 {
        cases.push(("os.chmod('data', 0)", "data: "));
        cases.push(("os.chmod('data', 0o400)", "data: "));
        cases.push(("os.mkdir('new'); os.chmod('new', 0)", "new: "));
        cases.push(("open('new', 'w'); os.chmod('new', 0)", "new: "));
        cases.push(("os.chmod('.', 0o400)", ".: "));
    }
    let after = watched(&[&["act", "[]"]]);
    let failing = cases.iter().map(|(code, _)| watched(&[&["python", code]]));
    let mut scenarios: Vec<_> = failing.collect();
    scenarios.push(after.clone());
    let reply = project.execute(json!({}), &scenarios);
    assert_eq!(changes(&reply, &after), [json!({"$map": []})]);
    let failures = reply["failures"].as_array().unwrap();
    assert_eq!(failures.len(), cases.len(), "{reply}");
    for (failure, (code, detail)) in failures.iter().zip(&cases) {
        let reason = failure["reason"].as_str().unwrap();
        assert!(reason.starts_with("changed files: "), "{code}: {reason}");
        assert!(reason.contains(detail), "{code}: {reason}");
    }
}

/// The driver as a process of its own: this test binary, which runs only the test below. Its
/// copies are in `temporary`.
fn driver(temporary: &Path) -> Child {
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", "command::the_driver_process", "--nocapture"]);
    for name in ["TMPDIR", "TMP", "TEMP"] {
        command.env(name, temporary);
    }
    command.env(DRIVER_PROCESS, "1");
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    // Nobody reads its output to the end.
    command.stderr(Stdio::null());
    command.spawn().unwrap()
}

const DRIVER_PROCESS: &str = "ATA_TEST_DRIVER_PROCESS";

/// No test by itself: what [`driver`] runs.
#[test]
fn the_driver_process() {
    if env::var_os(DRIVER_PROCESS).is_some() {
        serve(io::stdin().lock(), io::stdout()).unwrap();
    }
}

#[test]
fn memory_mb_accepts_zero_and_safe_max_and_kills_over_limit_programs() {
    let project = Project::new();
    let ok = scenario(&[&["read", "data/a.txt"]]);

    let zero_reply = project.execute(json!({"memory_mb": 0}), std::slice::from_ref(&ok));
    assert_eq!(stdout(&zero_reply, &ok), "a");

    let max_reply = project.execute(
        json!({"memory_mb": 9_007_199_254_740_991_u64}),
        std::slice::from_ref(&ok),
    );
    assert_eq!(stdout(&max_reply, &ok), "a");

    let hog = scenario(&[&[
        "python",
        "buf = bytearray(b'\\x01') * (128 * 1024 * 1024); time.sleep(5)",
    ]]);
    let after = numbered("read", "data/a.txt");
    let reply = project.execute(
        json!({"memory_mb": 48, "timeout_seconds": 10}),
        &[hog.clone(), after.clone()],
    );
    let failures = reply["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{reply}");
    assert_eq!(failures[0]["scenario_id"], hog.scenario_id.as_str());
    let reason = failures[0]["reason"].as_str().unwrap();
    assert!(reason.contains("memory limit (48 MiB)"), "{reason}");
    assert_eq!(stdout(&reply, &after), "a");
}

#[test]
fn the_copy_of_a_killed_driver_is_removed_by_the_next_one() {
    let project = Project::new();
    let temporary = tempfile::tempdir().unwrap();
    let read = scenario(&[&["read", "data/a.txt"]]);
    let requests = lines(&[
        ("initialize", project.initialize(BATCH, json!({}))),
        ("execute", json!({"scenarios": [read.to_json()]})),
    ]);
    // Returns the driver when it has run the scenario and waits for the next request.
    let start = || {
        let mut driver = driver(temporary.path());
        let input = driver.stdin.as_mut().unwrap();
        input.write_all(requests.as_bytes()).unwrap();
        let output = BufReader::new(driver.stdout.take().unwrap());
        let mut lines = output.lines().map(Result::unwrap);
        assert!(lines.any(|line| line.contains(&read.scenario_id)));
        driver
    };
    let copies = || -> Vec<_> {
        let entries = fs::read_dir(temporary.path()).unwrap();
        entries.map(|entry| entry.unwrap().file_name()).collect()
    };
    let mut killed = start();
    killed.kill().unwrap();
    killed.wait().unwrap();
    let left = copies();
    assert_eq!(left.len(), 1);

    let mut running = start();
    let now = copies();
    assert_eq!(now.len(), 1, "{now:?}");
    assert_ne!(now, left);
    // One that still runs keeps its copy.
    let mut other = start();
    assert!(copies().contains(&now[0]));
    for driver in [&mut running, &mut other] {
        drop(driver.stdin.take());
        driver.wait().unwrap();
    }
    assert!(copies().is_empty());
}

fn bytes_json(content: &[u8]) -> Json {
    Value {
        data: Data::Bytes(content.to_vec()),
        native: None,
    }
    .to_json()
}

fn run_with_files(args: &[&str], files: &[(&str, &[u8])]) -> Json {
    let files: Vec<_> = files
        .iter()
        .map(|(path, content)| json!([path, bytes_json(content)]))
        .collect();
    json!({"action": "run", "input": {"$map": [["args", args], ["files", {"$map": files}]]}})
}

fn scenario_steps(steps: Vec<Json>, components: &[&str]) -> Scenario {
    let points: Map<String, Json> = (0..steps.len())
        .map(|step| {
            let point = json!({"after_step": step, "components": components});
            (format!("after-{step}"), point)
        })
        .collect();
    Scenario::from_body(json!({"steps": steps, "points": points})).unwrap()
}

#[test]
fn step_input_files_are_staged_isolated_from_changed_files_and_cleaned_up() {
    let project = Project::new();
    let before = project.state();

    // Untouched staged files (flat, nested, binary, empty) are readable by the program,
    // visible via output_files if declared, and omitted from changed_files.
    let read_only = scenario_steps(
        vec![run_with_files(
            &[
                "python",
                "import sys; sys.stdout.buffer.write(open('in.txt','rb').read() + b'|' + open('sub/deep/bin','rb').read() + b'|' + open('empty','rb').read())",
            ],
            &[
                ("in.txt", b"hello"),
                ("sub/deep/bin", &[0, 1, 2, 255]),
                ("empty", b""),
            ],
        )],
        &["stdout", "stderr", "exit_code", "files", "changed_files"],
    );
    // The next scenario sees none of the previous scenario's staged files.
    let check_clean = scenario_steps(
        vec![run(&[
            "python",
            "import os; print(os.path.exists('in.txt'), os.path.exists('sub'), os.path.exists('empty'))",
        ])],
        &["stdout", "stderr", "exit_code", "changed_files"],
    );
    // Modifying a staged file (same length, same tick) or deleting it IS reported in
    // changed_files; deleting the last file in a staged directory reports the directory as empty.
    let modify = scenario_steps(
        vec![run_with_files(
            &["python", "open('in.txt','wb').write(b'world')"],
            &[("in.txt", b"hello")],
        )],
        &["exit_code", "changed_files"],
    );
    let delete = scenario_steps(
        vec![run_with_files(
            &["python", "import os; os.remove('sub/a.txt')"],
            &[("sub/a.txt", b"gone")],
        )],
        &["exit_code", "changed_files"],
    );
    // Touching mtime/permissions of a staged file without changing its bytes does not count.
    let touch = scenario_steps(
        vec![run_with_files(
            &[
                "python",
                "import os; os.utime('in.txt', (0, 0)); os.chmod('in.txt', 0o600)",
            ],
            &[("in.txt", b"hello")],
        )],
        &["exit_code", "changed_files"],
    );
    // Overwriting an existing run_files file overrides what the program sees, stays out of
    // changed_files if untouched, reports if changed back to the original run_files bytes, and
    // is restored for the next scenario.
    let override_kept = scenario_steps(
        vec![run_with_files(
            &["read", "data/a.txt"],
            &[("data/a.txt", b"override")],
        )],
        &["stdout", "stderr", "exit_code", "changed_files"],
    );
    let override_reverted = scenario_steps(
        vec![run_with_files(
            &["write", "data/a.txt", "a"],
            &[("data/a.txt", b"override")],
        )],
        &["exit_code", "changed_files"],
    );
    let restored = scenario_steps(
        vec![run(&["read", "data/a.txt"])],
        &["stdout", "stderr", "exit_code", "changed_files"],
    );

    let reply = project.execute(
        json!({"output_files": ["in.txt"]}),
        &[
            read_only.clone(),
            check_clean.clone(),
            modify.clone(),
            delete.clone(),
            touch.clone(),
            override_kept.clone(),
            override_reverted.clone(),
            restored.clone(),
        ],
    );
    assert_eq!(reply["failures"], json!([]), "{reply}");

    let obs = seen(&reply, &read_only);
    assert_eq!(obs["exit_code"], 0, "{}", text(&obs["stderr"]));
    match Value::from_json(&obs["stdout"]).unwrap().data {
        Data::Bytes(bytes) => assert_eq!(bytes, b"hello|\x00\x01\x02\xff|"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        obs["files"],
        json!({"$map": [["in.txt", bytes_json(b"hello")]]})
    );
    assert_eq!(obs["changed_files"], json!({"$map": []}));

    assert_eq!(stdout(&reply, &check_clean), "False False False\n");
    assert_eq!(changes(&reply, &check_clean), [json!({"$map": []})]);

    assert_eq!(
        changes(&reply, &modify),
        [json!({"$map": [["in.txt", bytes_json(b"world")]]})]
    );
    assert_eq!(
        changes(&reply, &delete),
        [json!({"$map": [["sub", {"$map": [["folder", true]]}], ["sub/a.txt", null]]})]
    );
    assert_eq!(changes(&reply, &touch), [json!({"$map": []})]);

    assert_eq!(stdout(&reply, &override_kept), "override");
    assert_eq!(changes(&reply, &override_kept), [json!({"$map": []})]);

    assert_eq!(
        changes(&reply, &override_reverted),
        [json!({"$map": [["data/a.txt", bytes_json(b"a")]]})]
    );
    assert_eq!(stdout(&reply, &restored), "a");
    assert_eq!(changes(&reply, &restored), [json!({"$map": []})]);

    // Also works without run_files (empty run directory) and cleans up between scenarios.
    let mut params = project.initialize(BATCH, json!({"program": ["python3", "-c", PROGRAM]}));
    params["slots"].as_object_mut().unwrap().remove("run_files");
    let execute = json!({"scenarios": [read_only.to_json(), check_clean.to_json(), modify.to_json(), delete.to_json()]});
    let replies = talk(&[("initialize", params), ("execute", execute)]);
    let empty_reply = &replies[1]["result"];
    assert_eq!(empty_reply["failures"], json!([]), "{empty_reply}");
    assert_eq!(changes(empty_reply, &read_only), [json!({"$map": []})]);
    assert_eq!(stdout(empty_reply, &check_clean), "False False False\n");
    assert_eq!(
        changes(empty_reply, &modify),
        [json!({"$map": [["in.txt", bytes_json(b"world")]]})]
    );
    assert_eq!(
        changes(empty_reply, &delete),
        [json!({"$map": [["sub", {"$map": [["folder", true]]}], ["sub/a.txt", null]]})]
    );

    assert_eq!(project.state(), before);
}

#[test]
fn step_input_files_work_across_steps_and_in_sequence_mode() {
    let project = Project::new();
    let multi = scenario_steps(
        vec![
            run_with_files(&["write", "out.txt", "made"], &[("a.txt", b"first")]),
            run_with_files(
                &["python", "open('a.txt','wb').write(b'mutated')"],
                &[("b.txt", b"second")],
            ),
            run_with_files(
                &[
                    "python",
                    "import sys; sys.stdout.write(open('a.txt').read() + ':' + open('b.txt').read())",
                ],
                &[("a.txt", b"restaged")],
            ),
        ],
        &["stdout", "stderr", "exit_code", "changed_files"],
    );
    let reply = project.execute(json!({}), std::slice::from_ref(&multi));
    assert_eq!(reply["failures"], json!([]), "{reply}");
    assert_eq!(
        changes(&reply, &multi),
        [
            json!({"$map": [["out.txt", bytes_json(b"made")]]}),
            json!({"$map": [["a.txt", bytes_json(b"mutated")], ["out.txt", bytes_json(b"made")]]}),
            json!({"$map": [["out.txt", bytes_json(b"made")]]}),
        ]
    );

    // Same behavior in ata-driver-sequence/0, and a bad `files` step fails only that scenario.
    let id = &multi.scenario_id;
    let bad_id = format!("sha256:{}", "9".repeat(64));
    let next_id = format!("sha256:{}", "8".repeat(64));
    let seq_step = |sid: &str, index: usize, step: Json| {
        let points = json!({"seen": ["changed_files"]});
        (
            "step",
            json!({"scenario_id": sid, "index": index, "step": step, "points": points}),
        )
    };
    let replies = talk(&[
        ("initialize", project.initialize(SEQUENCE, json!({}))),
        ("begin", json!({"scenario_id": id, "step_count": 2})),
        seq_step(
            id,
            0,
            run_with_files(&["write", "out.txt", "seq"], &[("a.txt", b"one")]),
        ),
        seq_step(
            id,
            1,
            run_with_files(&["read", "a.txt"], &[("b.txt", b"two")]),
        ),
        ("begin", json!({"scenario_id": bad_id, "step_count": 1})),
        seq_step(&bad_id, 0, run_with_files(&[], &[("../escape", b"x")])),
        ("begin", json!({"scenario_id": next_id, "step_count": 1})),
        seq_step(
            &next_id,
            0,
            run(&["python", "import os; assert not os.path.exists('a.txt')"]),
        ),
    ]);
    let seen_changes = |index: usize| {
        replies[index]["result"]["observations"][0]["observation"]["changed_files"].clone()
    };
    assert_eq!(
        seen_changes(2),
        json!({"$map": [["out.txt", bytes_json(b"seq")]]})
    );
    assert_eq!(
        seen_changes(3),
        json!({"$map": [["out.txt", bytes_json(b"seq")]]})
    );
    assert!(
        replies[5]["result"]["failure"]["reason"]
            .as_str()
            .unwrap()
            .contains("portable"),
        "{}",
        replies[5]
    );
    assert_eq!(seen_changes(7), json!({"$map": []}));
}

#[test]
fn invalid_step_input_files_and_collisions_fail_only_their_scenario() {
    let project = Project::new();
    let before = project.state();

    let two_mib_plus_one = vec![b'x'; (2 << 20) + 1];
    let two_mib = vec![b'y'; 2 << 20];
    let exact_four_mib = vec![b'z'; 4 << 20];

    let invalid_steps: Vec<(&str, Json, &str)> = vec![
        (
            "non-map",
            json!({"action": "run", "input": {"$map": [["args", []], ["files", ["a.txt"]]]}}),
            "wrong type",
        ),
        (
            "non-string-key",
            json!({"action": "run", "input": {"$map": [["args", []], ["files", {"$map": [[1, bytes_json(b"")]]}]]}}),
            "portable relative paths",
        ),
        (
            "non-bytes-value",
            json!({"action": "run", "input": {"$map": [["args", []], ["files", {"$map": [["a.txt", "text"]]}]]}}),
            "portable relative paths",
        ),
        ("empty-path", run_with_files(&[], &[("", b"x")]), "portable"),
        ("dot", run_with_files(&[], &[(".", b"x")]), "portable"),
        ("dotdot", run_with_files(&[], &[("..", b"x")]), "portable"),
        (
            "parent-traversal",
            run_with_files(&[], &[("a/../b", b"x")]),
            "portable",
        ),
        (
            "absolute",
            run_with_files(&[], &[("/abs", b"x")]),
            "portable",
        ),
        (
            "backslash",
            run_with_files(&[], &[("a\\b", b"x")]),
            "portable",
        ),
        ("colon", run_with_files(&[], &[("C:a", b"x")]), "portable"),
        ("nul", run_with_files(&[], &[("a\0b", b"x")]), "portable"),
        (
            "trailing-slash",
            run_with_files(&[], &[("a/", b"x")]),
            "portable",
        ),
        (
            "empty-segment",
            run_with_files(&[], &[("a//b", b"x")]),
            "portable",
        ),
        (
            "dot-git",
            run_with_files(&[], &[(".git/config", b"x")]),
            "ignored path segment",
        ),
        (
            "dot-ata",
            run_with_files(&[], &[("sub/.ata/x", b"x")]),
            "ignored path segment",
        ),
        (
            "ignored-name",
            run_with_files(&[], &[("sub/cache/x", b"x")]),
            "ignored path segment",
        ),
        (
            "overlapping-paths",
            run_with_files(&[], &[("dir", b"1"), ("dir/child", b"2")]),
            "overlap",
        ),
        (
            "total-over-max-capture",
            run_with_files(&[], &[("big1", &two_mib_plus_one), ("big2", &two_mib)]),
            "exceed",
        ),
        (
            "collides-with-dir",
            run_with_files(&[], &[("data", b"x")]),
            "directory",
        ),
        (
            "parent-is-file",
            run_with_files(&[], &[("data/a.txt/child", b"x")]),
            "not a directory",
        ),
    ];

    #[allow(unused_mut)]
    let mut scenarios: Vec<(String, Scenario, &str)> = invalid_steps
        .into_iter()
        .map(|(name, step, detail)| {
            (
                name.to_owned(),
                scenario_steps(vec![step], &["exit_code"]),
                detail,
            )
        })
        .collect();

    #[cfg(unix)]
    {
        scenarios.push((
            "collides-with-symlink".into(),
            scenario_steps(
                vec![run_with_files(&[], &[("data/link", b"x")])],
                &["exit_code"],
            ),
            "symlink",
        ));
        scenarios.push((
            "through-symlink-parent".into(),
            scenario_steps(
                vec![
                    run(&["python", "import os; os.symlink('data', 'symdir')"]),
                    run_with_files(&[], &[("symdir/x", b"x")]),
                ],
                &["exit_code"],
            ),
            "symlink",
        ));
    }

    let exact_ok = scenario_steps(
        vec![run_with_files(
            &[
                "python",
                "import sys; sys.stdout.write(str(len(open('max.bin','rb').read())))",
            ],
            &[("max.bin", &exact_four_mib)],
        )],
        &["stdout", "stderr", "exit_code", "changed_files"],
    );
    let after = scenario_steps(
        vec![run(&["read", "data/a.txt"])],
        &["stdout", "stderr", "exit_code", "changed_files"],
    );

    let mut batch: Vec<Scenario> = scenarios.iter().map(|(_, s, _)| s.clone()).collect();
    batch.push(exact_ok.clone());
    batch.push(after.clone());

    let reply = project.execute(json!({}), &batch);
    let failures = reply["failures"].as_array().unwrap();
    assert_eq!(failures.len(), scenarios.len(), "{reply}");
    for (name, sc, detail) in &scenarios {
        let reason = failures
            .iter()
            .find(|f| f["scenario_id"] == sc.scenario_id.as_str())
            .unwrap_or_else(|| panic!("expected failure for {name}: {reply}"))["reason"]
            .as_str()
            .unwrap();
        assert!(reason.contains(detail), "{name}: {reason}");
    }
    assert_eq!(stdout(&reply, &exact_ok), (4 << 20).to_string());
    assert_eq!(changes(&reply, &exact_ok), [json!({"$map": []})]);
    assert_eq!(stdout(&reply, &after), "a");
    assert_eq!(changes(&reply, &after), [json!({"$map": []})]);
    assert_eq!(project.state(), before);
}
