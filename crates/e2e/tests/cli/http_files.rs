//! Migrate an HTTP service that keeps its state in a JSON file and hands out random ids: the
//! shipped `http-sequence` driver observes the file, and ATA proposes to check the ids by type.
#![cfg(unix)]

use ata_types::json::serde_json::{Value, json};

use super::start::Project;

const APP: &str = r#"
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import uuid

def load():
    with open("db.json") as file:
        return json.load(file)

def save(db):
    with open("db.json", "w") as file:
        json.dump(db, file)

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send_json(self, status, data):
        raw = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        sent = json.loads(self.rfile.read(int(self.headers["content-length"])))
        db = load()
        post = {"id": uuid.uuid4().hex, "title": sent["title"]}
        db["posts"].append(post)
        save(db)
        self.send_json(201, post)

    def do_GET(self):
        posts = load()["posts"]
        if self.path == "/posts":
            return self.send_json(200, posts)
        wanted = self.path.rsplit("/", 1)[1]
        found = [post for post in posts if str(post["id"]) == wanted]
        self.send_json(200 if found else 404, found[0] if found else {"error": "none"})

server = HTTPServer(("127.0.0.1", 0), H)
print(server.server_address[1], flush=True)
server.serve_forever()
"#;

/// The new service. It is written apart from `APP`, because ATA refuses a copy of the original.
const PORT: &str = r#"
import http.server as web
import json as codec
import pathlib
import secrets

STATE = pathlib.Path("db.json")

def keep(state):
    STATE.write_text(codec.dumps(state))

class Posts(web.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        return

    def answer(self, code, value):
        out = codec.dumps(value).encode("utf-8")
        self.send_response(code)
        for name, text in (("content-type", "application/json"), ("content-length", len(out))):
            self.send_header(name, str(text))
        self.end_headers()
        self.wfile.write(out)

    def do_POST(self):
        length = int(self.headers.get("content-length", 0))
        title = codec.loads(self.rfile.read(length))["title"]
        state = codec.loads(STATE.read_text())
        entry = dict(id=secrets.token_hex(16), title=title)
        state["posts"] += [entry]
        keep(state)
        self.answer(201, entry)

    def do_GET(self):
        entries = codec.loads(STATE.read_text())["posts"]
        _, _, rest = self.path.partition("/posts")
        if not rest:
            self.answer(200, entries)
            return
        for entry in entries:
            if "/" + str(entry["id"]) == rest:
                self.answer(200, entry)
                return
        self.answer(404, {"error": "none"})

with web.HTTPServer(("127.0.0.1", 0), Posts) as running:
    print(running.server_port, flush=True)
    running.serve_forever()
"#;

const DB: &str = r#"{"posts": [{"id": "first", "title": "seed"}]}"#;

/// Every place where the id that the original makes up shows.
const ID_PATHS: [&str; 3] = [
    r#"created:$.changed_files{"db.json"}{"posts"}[1]{"id"}"#,
    r#"created:$.result.ok{"body"}{"id"}"#,
    r#"fetched:$.result.ok{"body"}{"id"}"#,
];

fn manifest() -> Value {
    let driver = |app: &str, inputs: Value, files: Value| {
        json!({
            "name": "http-sequence",
            "version": "0.1.0",
            "execution": "sequence",
            "command": ["ata", "driver", "http-sequence"],
            "files": [],
            "inputs": inputs,
            "slots": {
                "app": {"run_file": app},
                "launch": ["python3"],
                "run_files": {app: files, "db.json": {"shared_file": "db"}},
                "observations": ["result", "changed_files"],
            },
        })
    };
    json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": "posts",
        "version": "0.1.0",
        "operations": {"discover": {
            "mode": "default", "command": ["ata", "operation", "discover"],
        }},
        "sources": {"old": {"driver": driver(
            "app.py",
            json!({"original_files": ["service"], "shared_files": ["db"]}),
            json!({"original_file": "service"}),
        )}},
        "targets": {"new": {
            "prepare": {
                "mode": "default",
                "command": ["ata", "operation", "prepare"],
                "slots": {"artifacts": {"app": "app.py"}},
            },
            "driver": driver(
                "app.py",
                json!({"artifacts": ["app"], "shared_files": ["db"]}),
                json!({"artifact": "app"}),
            ),
            // This test checks file-observation snapshots, not sealed batch generation.
            "policy": {"sealed": {"batch_size": 0}},
        }},
        "files": {"pool": "pool.jsonl"},
        "original_files": {"service": "service/app.py"},
        "shared_files": {"db": "data/db.json"},
        "scenario_pools": {"posts": "pool"},
    })
}

fn request(method: &str, path: &str) -> Value {
    json!({"action": "request", "input": {"$map": [["method", method], ["path", path]]}})
}

/// Start the migration and check what `ata start` proposes. Returns the project and the proposal
/// that waits for a decision. The new service is already in the workspace.
fn started() -> (Project, String) {
    let project = Project::new();
    project.write("service/app.py", APP);
    project.write("data/db.json", DB);
    project.write("port/app.py", PORT);
    project.write("tool/ata-manifest.json", &manifest().to_string());
    project.write("tool/pool.jsonl", "");
    let post = json!({"action": "request", "input": {"$map": [
        ["method", "POST"],
        ["path", "/posts"],
        ["body", {"$map": [["title", "one"]]}],
        ["bind", {"$map": [["post", ["id"]]]}],
    ]}});
    let create = json!({
        "steps": [post, request("GET", "/posts/{post}")],
        "points": {
            "created": {"after_step": 0, "components": ["result", "changed_files"]},
            "fetched": {"after_step": 1, "components": ["result"]},
        },
    });
    // Runs after `create`: a post that stayed would be listed here, with an id to check by type.
    let list = json!({
        "steps": [request("GET", "/posts")],
        "points": {"listed": {"after_step": 0, "components": ["result"]}},
    });
    project.write("posts.jsonl", &format!("{create}\n{list}\n"));
    let report = project.ata(
        &[
            "start",
            "--manifest",
            "tool/ata-manifest.json",
            "--workspace",
            "port",
            "--inputs",
            "posts.jsonl",
        ],
        0,
    );
    assert_eq!(report["recording"]["pending"], json!([]), "{report}");
    let proposals = report["proposals"].as_array().expect("a proposal");
    assert_eq!(proposals.len(), 1, "{report}");
    assert_eq!(proposals[0]["match_type"], json!(ID_PATHS), "{report}");
    let proposal = proposals[0]["proposal"].as_str().unwrap().to_owned();
    (project, proposal)
}

fn approve(project: &Project, proposal: &str) {
    let approved = ata_testkit::run_in_terminal(
        &project.command(&["decide", proposal, "--approve"]),
        &format!("{proposal}\n"),
    );
    assert_eq!(approved.status.code(), Some(0), "{approved:?}");
}

/// The final check of a new service that is `PORT` with `from` replaced by `to` has to report a
/// difference at `path`.
fn fails_at(from: &str, to: &str, path: &str) {
    let (project, proposal) = started();
    approve(&project, &proposal);
    let wrong = PORT.replace(from, to);
    assert_ne!(wrong, PORT);
    project.write("port/app.py", &wrong);
    let report = project.ata(&["--final", "posts"], 1);
    let unit = &report["units"][0];
    assert_eq!(unit["event"]["passed"], false, "{report}");
    let differences = unit["differences"].as_array().unwrap();
    assert!(
        differences.iter().any(|d| d["example"]["path"] == path),
        "no difference at {path}: {report}"
    );
}

#[test]
fn http_random_ids_pass_once_the_type_check_is_approved() {
    let (project, proposal) = started();
    let undecided = project.ata(&["--final", "posts"], 1);
    assert_eq!(undecided["units"][0]["event"]["passed"], false);
    approve(&project, &proposal);
    let report = project.ata(&["--final", "posts"], 0);
    assert_eq!(report["end_state"], "done", "{report}");
    let by_type = report["units"][0]["checked_by_type"].as_array();
    let paths: Vec<&Value> = by_type
        .into_iter()
        .flatten()
        .map(|entry| &entry["path"])
        .collect();
    assert_eq!(json!(paths), json!(ID_PATHS), "{report}");
}

#[test]
fn http_a_file_of_another_name_fails() {
    fails_at(
        "STATE.write_text(",
        "pathlib.Path(\"data.json\").write_text(",
        r#"created:$.changed_files{"data.json"}"#,
    );
}

#[test]
fn http_a_file_that_is_not_written_fails() {
    fails_at(
        "        keep(state)\n",
        "",
        r#"created:$.changed_files{"db.json"}"#,
    );
}

#[test]
fn http_a_corrupted_value_inside_the_json_file_fails() {
    fails_at(
        "        keep(state)\n",
        "        state[\"posts\"][0][\"title\"] = \"lost\"\n        keep(state)\n",
        r#"created:$.changed_files{"db.json"}{"posts"}[0]{"title"}"#,
    );
}

#[test]
fn http_a_number_as_id_in_the_response_fails() {
    fails_at(
        "self.answer(201, entry)",
        "self.answer(201, {**entry, \"id\": 7})",
        r#"created:$.result.ok{"body"}{"id"}"#,
    );
}

#[test]
fn http_a_number_as_id_only_in_the_file_fails() {
    fails_at(
        "        keep(state)\n",
        "        state[\"posts\"][-1] = {**entry, \"id\": 7}\n        keep(state)\n",
        r#"created:$.changed_files{"db.json"}{"posts"}[1]{"id"}"#,
    );
}
