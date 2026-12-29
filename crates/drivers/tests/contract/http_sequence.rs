//! Services of the `http-sequence` driver run in copies of the files that the manifest names, and
//! what they do to them is observed (data-model §2.7).

use std::{fs, io::Cursor, net::TcpStream, path::PathBuf};

use ata_drivers::builtin::http_sequence::serve;
use ata_types::{
    json::{
        parse_strict,
        serde_json::{Value as Json, json},
    },
    value::{Data, Value},
};
use tempfile::TempDir;

use crate::lines;

/// Runs the Python code in each request's body, which may set the response.
const APP: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading, time
from http.server import BaseHTTPRequestHandler, HTTPServer

def write(path, text):
    with open(path, "wb") as file:
        file.write(text.encode())

class H(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        code = self.rfile.read(int(self.headers["content-length"]))
        scope = {**globals(), "path": self.path, "answer": None, "kind": "application/json", "place": ""}
        exec(code, scope)
        answer = scope["answer"]
        raw = answer if isinstance(answer, bytes) else json.dumps(answer).encode()
        self.send_response(200)
        self.send_header("content-type", scope["kind"])
        self.send_header("content-length", str(len(raw)))
        self.send_header("x-place", scope["place"])
        self.end_headers()
        self.wfile.write(raw)

server = HTTPServer(("127.0.0.1", 0), H)
print(server.server_address[1], flush=True)
server.serve_forever()
"#;

/// A project with a service `app.py` and a folder `data`.
struct Project(TempDir);

impl Project {
    fn new() -> Self {
        let project = Self(tempfile::tempdir().unwrap());
        fs::create_dir(project.path("data")).unwrap();
        fs::write(project.path("app.py"), APP).unwrap();
        fs::write(project.path("data/state.json"), "[1]").unwrap();
        project
    }

    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    fn text(&self, path: &str) -> String {
        self.path(path).to_str().unwrap().to_owned()
    }

    /// The parameters of `initialize`. `null` in `extra` takes a usual slot away.
    fn initialize(&self, extra: Json) -> Json {
        let mut slots = json!({
            "app": "app.py",
            "launch": ["python3"],
            "run_files": {"data": {"shared_file": "data"}},
        });
        for (key, value) in extra.as_object().unwrap() {
            slots[key] = value.clone();
        }
        slots
            .as_object_mut()
            .unwrap()
            .retain(|_, slot| !slot.is_null());
        json!({
            "protocols": ["ata-driver-sequence/0"],
            "side": "original",
            "root": self.text(""),
            "slots": slots,
            "bindings": {
                "files": {},
                "lock_files": {},
                "artifacts": {},
                "original_files": {"app": self.text("app.py")},
                "shared_files": {"data": self.text("data")},
                "ignored_names": ["cache"],
            },
        })
    }

    /// The results of all steps of all scenarios, in one session. Every step is looked at, at a
    /// point with these components.
    fn run(&self, slots: Json, components: &[&str], scenarios: &[&[&str]]) -> Vec<Vec<Json>> {
        let mut requests = vec![("initialize", self.initialize(slots))];
        for (number, steps) in scenarios.iter().enumerate() {
            let id = format!("sha256:{number:064x}");
            let begin = json!({"scenario_id": id, "step_count": steps.len()});
            requests.push(("begin", begin));
            for (index, code) in steps.iter().enumerate() {
                let points = json!({"seen": components});
                let step = post("/", code);
                requests.push((
                    "step",
                    json!({"scenario_id": id, "index": index, "step": step, "points": points}),
                ));
            }
        }
        let mut replies = talk(&requests).into_iter();
        let mut result = || {
            let reply = replies.next().unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            reply["result"].clone()
        };
        result();
        let mut results = Vec::new();
        for steps in scenarios {
            result();
            results.push(steps.iter().map(|_| result()).collect());
        }
        results
    }
}

/// The replies of one driver session.
fn talk(requests: &[(&str, Json)]) -> Vec<Json> {
    let mut output = Vec::new();
    serve(Cursor::new(lines(requests)), &mut output).unwrap();
    let lines = std::str::from_utf8(&output).unwrap().lines();
    lines.map(|line| parse_strict(line).unwrap()).collect()
}

fn post(path: &str, code: &str) -> Json {
    let body = bytes(code);
    json!({"action": "request", "input": {"$map": [
        ["method", "POST"], ["path", path], ["body", body],
    ]}})
}

fn bytes(text: &str) -> Json {
    let data = Data::Bytes(text.into());
    Value { data, native: None }.to_json()
}

/// What was observed after a step.
fn seen<'a>(result: &'a Json, component: &str) -> &'a Json {
    let seen = &result["observations"][0]["observation"][component];
    assert!(!seen.is_null(), "{result}");
    seen
}

fn body(result: &Json) -> &Json {
    let parts = &seen(result, "result")["ok"]["$map"];
    assert_eq!(parts[2][0], "body", "{result}");
    &parts[2][1]
}

#[test]
fn a_scenario_sees_nothing_of_the_one_before() {
    let project = Project::new();
    let look = "answer = [sorted(os.listdir()), sorted(os.listdir('data')), open('data/state.json').read()]";
    let results = project.run(
        json!({}),
        &["result", "changed_files"],
        &[
            &["write('data/state.json', '[2]'); write('new', '')", look],
            &[look],
            // It goes on until the service is stopped.
            &["def spoil():
    while True:
        write('late', '')
threading.Thread(target=spoil, daemon=True).start()"],
            &["time.sleep(0.1)", look],
        ],
    );
    let nothing = json!({"$map": []});
    let start = json!([["data"], ["state.json"], "[1]"]);
    assert_eq!(
        body(&results[0][1]),
        &json!([["data", "new"], ["state.json"], "[2]"])
    );
    for last in [&results[1][0], &results[3][1]] {
        assert_eq!(body(last), &start);
        assert_eq!(seen(last, "changed_files"), &nothing);
    }
    let state = fs::read_to_string(project.path("data/state.json")).unwrap();
    assert_eq!(state, "[1]");
}

#[test]
fn files_are_seen_after_every_step() {
    let project = Project::new();
    let results = project.run(
        json!({
            "output_files": ["out/log", "data/state.json"],
            "observations": ["result", "files", "changed_files"],
        }),
        &["files", "changed_files"],
        &[&[
            "answer = 1",
            "os.mkdir('out'); write('out/log', 'a'); os.mkdir('empty'); write('cache', 'x')",
            "write('out/log', 'ab'); os.remove('data/state.json')",
        ]],
    );
    let state = json!(["data/state.json", [1]]);
    let folder = json!({"$map": [["folder", true]]});
    for (step, files, changed) in [
        (0, json!([state]), json!([])),
        (
            1,
            json!([["out/log", bytes("a")], state]),
            json!([["empty", folder], ["out/log", bytes("a")]]),
        ),
        (
            2,
            json!([["out/log", bytes("ab")]]),
            json!([
                ["data", folder],
                ["data/state.json", null],
                ["empty", folder],
                ["out/log", bytes("ab")],
            ]),
        ),
    ] {
        let result = &results[0][step];
        assert_eq!(seen(result, "files"), &json!({"$map": files}));
        assert_eq!(seen(result, "changed_files"), &json!({"$map": changed}));
    }
}

#[test]
fn json_files_are_values_and_all_others_bytes() {
    let project = Project::new();
    let nested = |levels: usize| format!("{}{}", "[".repeat(levels), "]".repeat(levels));
    let deep = json!({"$map": [["$map", {"$map": []}]]});
    let mut cases = vec![
        ("[]".to_owned(), Some(json!([]))),
        ("{}".into(), Some(json!({"$map": []}))),
        (
            " {\"b\": [1, 1.0, -0, 9007199254740993],\n \"a\": \"\\u00e9é\\n\"} ".into(),
            Some(json!({"$map": [
                ["b", [1, {"$float": 1}, {"$float": "-0"}, {"$int": "9007199254740993"}]],
                ["a", "éé\n"],
            ]})),
        ),
        // Not the forms of a link and of a folder.
        (
            r#"{"link": 1}"#.into(),
            Some(json!({"$map": [["link", 1]]})),
        ),
        (
            r#"{"link": "x", "to": "y"}"#.into(),
            Some(json!({"$map": [["link", "x"], ["to", "y"]]})),
        ),
        (
            r#"{"folder": false}"#.into(),
            Some(json!({"$map": [["folder", false]]})),
        ),
        (r#"{"$map": {}}"#.into(), Some(deep)),
        (nested(1021), Some(parse_strict(&nested(1021)).unwrap())),
    ];
    for other in [
        "",
        "null",
        "true",
        "1",
        "\"text\"",
        r#"{"link": "x"}"#,
        r#" {"link":"\u0078"} "#,
        r#"{"folder": true}"#,
        r#"{"a": 1, "a": 1}"#,
        r#"[{"a": 1, "\u0061": 2}]"#,
        "[1,]",
        "[1] [2]",
        "{\"a\": 1}\n{\"a\": 2}\n",
        "\u{feff}[]",
    ] {
        cases.push((other.into(), None));
    }
    // More than a reply may hold, and more than a stack may.
    for levels in [1022, 1024, 1_000_000] {
        cases.push((nested(levels), None));
    }
    for levels in [341, 1024] {
        let text = format!("{}1{}", "{\"a\":".repeat(levels), "}".repeat(levels));
        cases.push((text, None));
    }

    let names: Vec<_> = (0..cases.len()).map(|n| format!("{n:02}")).collect();
    let writes = cases.iter().zip(&names).map(|((text, _), name)| {
        // Python reads a JSON string as the same text.
        format!("write('{name}', {})", json!(text))
    });
    let code = writes.collect::<Vec<_>>().join("\n") + "\nopen('raw', 'wb').write(b'[\"\\xff\"]')";
    let results = project.run(
        json!({"output_files": names}),
        &["files", "changed_files"],
        &[&[&code]],
    );
    for component in ["files", "changed_files"] {
        let files = seen(&results[0][0], component)["$map"].as_array().unwrap();
        for ((text, value), file) in cases.iter().zip(files) {
            let expected = value.clone().unwrap_or_else(|| bytes(text));
            // Some are too long to print.
            let start: String = text.chars().take(99).collect();
            assert!(file[1] == expected, "{component}: {start}");
        }
    }
    let changed = seen(&results[0][0], "changed_files");
    let raw = changed["$map"].as_array().unwrap().last().unwrap();
    assert_eq!(raw, &json!(["raw", {"$bytes": "WyL/Il0="}]));
}

#[test]
fn the_path_of_the_run_directory_is_not_shown() {
    let project = Project::new();
    let results = project.run(
        json!({"headers": ["x-place"]}),
        &["result", "changed_files"],
        &[&[
            "here = os.getcwd()
place = f'in {here}'
answer = {here: [here + '/x', here + '-old', here + 'é']}
write('a.json', json.dumps([here]).replace('/', '\\\\/'))
write('b.txt', f'in {here}.')",
            "kind = 'text/plain'; answer = os.getcwd().encode()",
        ]],
    );
    let first = &results[0][0];
    let headers = &seen(first, "result")["ok"]["$map"][1];
    assert_eq!(
        headers,
        &json!(["headers", {"$map": [["x-place", "in /run-directory"]]}])
    );
    let entry = &body(first)["$map"][0];
    assert_eq!(entry[0], "/run-directory");
    assert_eq!(entry[1][0], "/run-directory/x");
    // These are other files.
    for (index, end) in [(1, "run-directory-old"), (2, "run-directoryé")] {
        let other = entry[1][index].as_str().unwrap();
        assert!(
            other.ends_with(end) && other.len() > end.len() + 1,
            "{other}"
        );
    }
    let expected = json!({"$map": [
        ["a.json", ["/run-directory"]],
        ["b.txt", bytes("in /run-directory.")],
    ]});
    assert_eq!(seen(first, "changed_files"), &expected);
    assert_eq!(body(&results[0][1]), &bytes("/run-directory"));
}

#[test]
fn a_bound_path_goes_back_to_the_service_as_it_was() {
    let project = Project::new();
    let id = format!("sha256:{:064x}", 0);
    let mut first = post("/", "answer = {'at': os.getcwd()}");
    let bind = json!(["bind", {"$map": [["at", ["at"]]]}]);
    first["input"]["$map"].as_array_mut().unwrap().push(bind);
    let second = post("/?{at}", "answer = path == '/?' + os.getcwd()");
    let step = |index: usize, step: Json| {
        let points = json!({"seen": ["result"]});
        let params = json!({"scenario_id": id, "index": index, "step": step, "points": points});
        ("step", params)
    };
    let replies = talk(&[
        ("initialize", project.initialize(json!({}))),
        ("begin", json!({"scenario_id": id, "step_count": 2})),
        step(0, first),
        step(1, second),
    ]);
    let at = json!({"$map": [["at", "/run-directory"]]});
    assert_eq!(body(&replies[2]["result"]), &at);
    assert_eq!(body(&replies[3]["result"]), &json!(true));
}

#[test]
fn the_service_can_be_a_file_of_the_run_directory() {
    let project = Project::new();
    let look = "answer = [os.path.abspath(sys.argv[0]), sorted(os.listdir())]";
    let run_files = json!({"in/app.py": {"original_file": "app"}});
    let slots = json!({"app": {"run_file": "in/app.py"}, "run_files": run_files});
    let results = project.run(slots.clone(), &["result"], &[&[look]]);
    let shown = body(&results[0][0]);
    let path = shown[0].as_str().unwrap().replace('\\', "/");
    assert_eq!(path, "/run-directory/in/app.py");
    assert_eq!(shown[1], json!(["in"]));

    // Without `launch`, and named by it, the file starts by itself.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(project.path("app.py"), mode).unwrap();
        for launch in [json!(null), json!(["{app}", "x"])] {
            let mut slots = slots.clone();
            slots["launch"] = launch;
            let results = project.run(slots, &["result"], &[&[look]]);
            assert_eq!(body(&results[0][0]), shown);
        }
    }
}

#[test]
fn without_run_files_nothing_changes() {
    let project = Project::new();
    let slots = json!({"run_files": null, "observations": ["result"]});
    let reply = &talk(&[("initialize", project.initialize(slots.clone()))])[0]["result"];
    assert_eq!(reply["observations"], json!(["result"]));
    let results = project.run(slots.clone(), &["result"], &[&["answer = os.getcwd()"]]);
    let shown = body(&results[0][0]).as_str().unwrap();
    let project_path = project.path("").canonicalize().unwrap();
    assert_eq!(PathBuf::from(shown).canonicalize().unwrap(), project_path);

    let results = project.run(slots, &["changed_files"], &[&["answer = 1"]]);
    let reason = results[0][0]["failure"]["reason"].as_str().unwrap();
    assert!(reason.contains("unsupported component"), "{reason}");

    // An empty list is a folder without files, not a missing slot.
    let slots = json!({"run_files": {}});
    let reply = &talk(&[("initialize", project.initialize(slots.clone()))])[0]["result"];
    let all = json!(["result", "files", "changed_files"]);
    assert_eq!(reply["observations"], all);
    let look = "answer = [os.getcwd(), os.listdir()]";
    let results = project.run(slots, &["result"], &[&[look]]);
    assert_eq!(body(&results[0][0]), &json!(["/run-directory", []]));
}

#[test]
fn a_configuration_that_cannot_work_is_refused() {
    let project = Project::new();
    let run_file = json!({"run_file": "app.py"});
    for (slots, detail) in [
        (json!({"run_files": null, "output_files": []}), "run_files"),
        (
            json!({"run_files": null, "observations": ["files"]}),
            "run_files",
        ),
        (
            json!({"run_files": null, "observations": ["result", "changed_files"]}),
            "run_files",
        ),
        (json!({"run_files": null, "app": run_file}), "run_files"),
        (json!({"app": run_file}), "does not exist"),
        (json!({"app": {"run_file": "data"}}), "not a regular file"),
        (json!({"app": {"run_file": "../app.py"}}), "portable"),
        (json!({"launch": [run_file]}), "slot launch"),
        (json!({"run_files": []}), "must be an object"),
        (
            json!({"run_files": {"a": {"shared_file": "no"}}}),
            "unknown shared_file binding",
        ),
        (json!({"output_files": ["a", "a"]}), "distinct"),
        (json!({"output_files": ["../a"]}), "portable"),
        (json!({"observations": ["stdout"]}), "unsupported"),
        (json!({"memory_mb": -1}), "memory_mb"),
        (json!({"memory_mb": 1.5}), "memory_mb"),
        (json!({"memory_mb": "64"}), "memory_mb"),
        (json!({"memory_mb": true}), "memory_mb"),
        (json!({"memory_mb": 9_007_199_254_740_992_u64}), "memory_mb"),
    ] {
        let reply = &talk(&[("initialize", project.initialize(slots.clone()))])[0];
        assert_eq!(reply["error"]["code"], -32602, "{slots}: {reply}");
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(message.contains(detail), "{slots}: {message}");
    }
    // `Project::initialize` drops `null` slots, so insert `"memory_mb": null` explicitly.
    let mut null_memory = project.initialize(json!({}));
    null_memory["slots"]["memory_mb"] = Json::Null;
    let reply = &talk(&[("initialize", null_memory)])[0];
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("memory_mb"),
        "{reply}"
    );
}

#[test]
fn no_service_goes_on_after_its_scenario() {
    let project = Project::new();
    let ports = project.path("ports");
    let note = format!(
        "with open({}, 'a') as file: print(server.server_address[1], file=file)",
        json!(ports)
    );
    let fails = format!("{note}\nos.mkdir('out')");
    let slots = json!({"output_files": ["out"]});
    project.run(slots, &["files"], &[&[&note], &[&fails]]);

    // The session ends in the middle of a scenario, without `shutdown`.
    let id = format!("sha256:{:064x}", 0);
    let step = json!({"scenario_id": id, "index": 0, "step": post("/", &note), "points": {}});
    talk(&[
        ("initialize", project.initialize(json!({}))),
        ("begin", json!({"scenario_id": id, "step_count": 2})),
        ("step", step),
    ]);
    let ports = fs::read_to_string(ports).unwrap();
    assert_eq!(ports.lines().count(), 3);
    for port in ports.lines() {
        let port = port.parse::<u16>().unwrap();
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "{port}");
    }
}

#[test]
fn memory_mb_accepts_zero_and_safe_max_and_kills_over_limit_services() {
    let project = Project::new();
    let zero_results = project.run(json!({"memory_mb": 0}), &["result"], &[&["answer = 1"]]);
    assert_eq!(body(&zero_results[0][0]), &json!(1));

    let max_results = project.run(
        json!({"memory_mb": 9_007_199_254_740_991_u64}),
        &["result"],
        &[&["answer = 2"]],
    );
    assert_eq!(body(&max_results[0][0]), &json!(2));

    let hog_code = "buf = bytearray(b'\\x01') * (128 * 1024 * 1024); time.sleep(5)";
    let results = project.run(
        json!({"memory_mb": 48, "timeout_seconds": 10}),
        &["result"],
        &[&[hog_code], &["answer = 3"]],
    );
    let reason = results[0][0]["failure"]["reason"].as_str().unwrap();
    assert!(reason.contains("memory limit (48 MiB)"), "{reason}");
    assert_eq!(body(&results[1][0]), &json!(3));

    fs::write(
        project.path("hog.py"),
        "import time\nbuf = bytearray(b'\\x01') * (128 * 1024 * 1024)\ntime.sleep(5)\n",
    )
    .unwrap();
    let startup_results = project.run(
        json!({"app": "hog.py", "memory_mb": 48, "timeout_seconds": 10}),
        &["result"],
        &[&["answer = 4"]],
    );
    let startup_reason = startup_results[0][0]["failure"]["reason"].as_str().unwrap();
    assert!(
        startup_reason.contains("memory limit (48 MiB)"),
        "{startup_reason}"
    );
}

#[test]
fn files_that_cannot_be_reported_fail_only_their_scenario() {
    let project = Project::new();
    let mut cases = vec![
        ("files", "os.mkdir('out')", "not a regular file"),
        ("files", "write('out', 'x' * (5 << 20))", "exceeds"),
        (
            "changed_files",
            "write('a', 'x' * (5 << 19)); write('b', 'x' * (5 << 19))",
            "too large",
        ),
    ];
    // Other systems refuse such a name.
    if cfg!(target_os = "linux") {
        cases.push(("changed_files", "open(b'\\xff', 'w')", "is not UTF-8"));
    }
    for (component, code, detail) in cases {
        let slots = json!({"output_files": ["out"]});
        let results = project.run(slots, &[component], &[&[code], &["answer = 1"]]);
        let reason = results[0][0]["failure"]["reason"].as_str().unwrap();
        assert!(reason.contains(detail), "{code}: {reason}");
        assert_eq!(seen(&results[1][0], component), &json!({"$map": []}));
    }
}
