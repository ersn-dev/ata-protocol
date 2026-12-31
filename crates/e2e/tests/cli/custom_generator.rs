//! End-to-end tests for custom generators (`ata add --as generator`) in `ata --final`:
//! catching domain-specific bugs missed by generic `multiply`, digest binding in `revealed-batch:0`,
//! and custom/HTTP manifest support.

use ata_types::json::{
    parse_strict,
    serde_json::{self, Value, json},
};

use super::start::Project;

/// Old CLI: validates `CHK-<payload>-<crc>` where `crc = sum(ord(c)) % 97`.
/// Valid payloads starting with `VIP` get a `vip:` prefix; others get `ok:`.
const CHECKSUM_OLD: &str = r#"import sys
if len(sys.argv) != 2:
    print("usage")
    sys.exit(2)
token = sys.argv[1]
parts = token.split("-")
if len(parts) != 3 or parts[0] != "CHK" or not parts[1] or not parts[2].isdigit():
    print("invalid")
    sys.exit(0)
payload, crc = parts[1], int(parts[2])
if sum(ord(c) for c in payload) % 97 != crc:
    print("bad-checksum")
    sys.exit(0)
tag = "vip" if payload.startswith("VIP") else "ok"
print(f"{tag}:{len(payload)}:{payload.upper()}")
"#;

/// Independently written buggy port: misses the `VIP` prefix branch on valid checksummed tokens.
const CHECKSUM_NEW_BUGGY: &str = r#"from sys import argv, exit as stop
def evaluate(raw):
    fields = raw.split("-")
    bad_shape = len(fields) != 3 or fields[0] != "CHK" or len(fields[1]) == 0 or not fields[2].isdigit()
    if bad_shape:
        return "invalid"
    text, expected = fields[1], int(fields[2])
    total = 0
    for ch in text:
        total += ord(ch)
    if (total % 97) != expected:
        return "bad-checksum"
    return "ok:" + str(len(text)) + ":" + text.upper()
if len(argv) != 2:
    print("usage")
    stop(2)
print(evaluate(argv[1]))
"#;

/// Independently written fixed port matching `CHECKSUM_OLD`.
const CHECKSUM_NEW_FIXED: &str = r#"from sys import argv, exit as stop
def evaluate(raw):
    fields = raw.split("-")
    bad_shape = len(fields) != 3 or fields[0] != "CHK" or len(fields[1]) == 0 or not fields[2].isdigit()
    if bad_shape:
        return "invalid"
    text, expected = fields[1], int(fields[2])
    total = 0
    for ch in text:
        total += ord(ch)
    if (total % 97) != expected:
        return "bad-checksum"
    kind = "vip" if text[:3] == "VIP" else "ok"
    return kind + ":" + str(len(text)) + ":" + text.upper()
if len(argv) != 2:
    print("usage")
    stop(2)
print(evaluate(argv[1]))
"#;

/// Domain generator: emits valid checksummed tokens seeded by `ATA_SEED`, including `VIP` payloads.
const CHECKSUM_GEN: &str = r#"import json, os, random, sys
count = int(sys.argv[-1])
seed = int(os.environ["ATA_SEED"])
assert int(os.environ["ATA_COUNT"]) == count
rng = random.Random(seed)
alphabet = "abcdefghijklmnopqrstuvwxyz0123456789"
for i in range(count):
    prefix = "VIP" if i % 4 == 0 else "STD"
    body = prefix + "".join(rng.choice(alphabet) for _ in range(6)) + str(i)
    crc = sum(ord(c) for c in body) % 97
    print(json.dumps({"args": [f"CHK-{body}-{crc:02d}"]}))
"#;

fn revealed_batch(project: &Project, revealed_digest: &str) -> Value {
    let hex = revealed_digest
        .strip_prefix("sha256:")
        .expect("sha256 digest");
    let raw = project.read(&format!(".ata/objects/{hex}"));
    parse_strict(&raw).expect("valid revealed-batch JSON")
}

#[test]
fn custom_generator_catches_checksum_bug_missed_by_multiply_and_binds_digest() {
    let project = Project::new();
    project.write("src/old.py", CHECKSUM_OLD);
    project.write("port/new.py", CHECKSUM_NEW_BUGGY);
    // `sum(ord(c) for c in "abc") % 97 == 3`: valid non-VIP token.
    project.write("inputs.jsonl", "{\"args\":[\"CHK-abc-03\"]}\n");
    project.start(&[], 0);

    // 1. Without the custom generator, generic `multiply` mutation never hits a valid checksummed
    //    `VIP` token, so `ata --final` passes despite the planted bug.
    let before = project.ata(&["--final"], 0);
    let unit_before = &before["units"][0];
    assert_eq!(unit_before["passed"], true, "{before}");
    assert_eq!(unit_before["end_state"], "done", "{before}");
    assert!(unit_before.get("generators").is_none(), "{before}");

    // 2. Register the domain generator and trigger a fresh check on the still-buggy port;
    //    `ata --final` runs the generator in an independent `generator` batch alongside
    //    `multiply`'s `start` batch and catches the bug.
    project.write("gen.py", CHECKSUM_GEN);
    let added = project.ata(&["add", "python3 gen.py", "--as", "generator"], 0);
    assert_eq!(added["as"], "generator", "{added}");
    assert_eq!(added["next"], "ata diff", "{added}");

    project.write("port/new.py", &format!("{CHECKSUM_NEW_BUGGY}# rev2\n"));
    let caught = project.ata(&["--final"], 1);
    let unit_caught = &caught["units"][0];
    assert_eq!(unit_caught["passed"], false, "{caught}");
    assert_eq!(unit_caught["end_state"], "fix", "{caught}");

    // Verify independent `start` and `generator` batches both ran (no thinning of `multiply`).
    let batches = unit_caught["independence"]["sealed"]["batches"]
        .as_array()
        .expect("sealed batches");
    let origins: Vec<&str> = batches
        .iter()
        .map(|b| b["made_from"].as_str().unwrap())
        .collect();
    assert!(origins.contains(&"start"), "{batches:?}");
    assert!(origins.contains(&"generator"), "{batches:?}");

    // Verify generator `{command, digest}` is surfaced in the JSON report and bound in
    // `revealed-batch:0` provenance with `seed` omitted.
    let generators = unit_caught["generators"].as_array().expect("generators");
    assert_eq!(generators.len(), 1, "{unit_caught}");
    assert_eq!(generators[0]["command"], "python3 gen.py");
    let gen_digest = generators[0]["digest"].as_str().expect("generator digest");
    assert!(gen_digest.starts_with("sha256:"), "{gen_digest}");

    let revealed_digest = unit_caught["event"]["revealed_digest"]
        .as_str()
        .expect("revealed_digest");
    let revealed = revealed_batch(&project, revealed_digest);
    let entries = revealed["entries"].as_array().expect("revealed entries");
    let gen_entries: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry["scenario"]["provenance"]
                .as_array()
                .is_some_and(|prov| {
                    prov.iter().any(|record| {
                        record["producer"]["name"] == "generator.gen.py"
                            && record["producer"]["version"] == "custom"
                            && record["producer"]["digest"] == gen_digest
                    })
                })
        })
        .collect();
    assert!(
        gen_entries.len() >= 30,
        "expected >= 30 generator scenarios in revealed batch, got {}",
        gen_entries.len()
    );
    for entry in &gen_entries {
        let record = &entry["scenario"]["provenance"][0];
        assert!(
            record["seed"].is_null(),
            "secret seed must never be published in provenance: {record}"
        );
    }

    // 3. Fix the port and verify `ata --final` now passes and shows the generator digest in CLI
    //    output; editing `gen.py` without changing the target keeps the cached bound digest, while
    //    a fresh check picks up the new digest.
    project.write("port/new.py", CHECKSUM_NEW_FIXED);
    let fixed_text = project.shown(&["--final", "--verbose"]);
    assert!(
        fixed_text.contains(&format!("generator: python3 gen.py ({gen_digest})")),
        "{fixed_text}"
    );
    assert!(fixed_text.contains("Passed."), "{fixed_text}");

    project.write("gen.py", &format!("{CHECKSUM_GEN}\n# v2\n"));
    // Cached reuse keeps the bound digest from the revealed batch rather than live disk.
    let cached = project.ata(&["--final"], 0);
    assert_eq!(cached["units"][0]["cached"], true, "{cached}");
    assert_eq!(
        cached["units"][0]["generators"][0]["digest"], gen_digest,
        "{cached}"
    );
    project.write("port/new.py", &format!("{CHECKSUM_NEW_FIXED}# rev3\n"));
    let v2 = project.ata(&["--final"], 0);
    let gen_digest_v2 = v2["units"][0]["generators"][0]["digest"]
        .as_str()
        .expect("v2 digest");
    assert_ne!(gen_digest, gen_digest_v2);
}

const HTTP_APP_OLD: &str = r#"from http.server import BaseHTTPRequestHandler, HTTPServer
import json

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *args):
        pass
    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("content-length") or 0))
        body = json.loads(raw)
        code = body.get("code", "")
        ok = code.startswith("OK-") and len(code) == 8
        resp = json.dumps({"valid": ok, "tier": "gold" if ok and code.endswith("9") else "std"}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(resp)))
        self.end_headers()
        self.wfile.write(resp)

server = HTTPServer(("127.0.0.1", 0), H)
print(server.server_address[1], flush=True)
server.serve_forever()
"#;

const HTTP_APP_NEW_BUGGY: &str = r#"import http.server as srv, json as js

class TargetHandler(srv.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *rest):
        return None
    def do_POST(self):
        size = int(self.headers.get("content-length", "0"))
        payload = js.loads(self.rfile.read(size).decode("utf-8"))
        token = str(payload.get("code", ""))
        matched = len(token) == 8 and token[:3] == "OK-"
        out = js.dumps({"valid": matched, "tier": "std"}).encode("utf-8")
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

httpd = srv.HTTPServer(("127.0.0.1", 0), TargetHandler)
print(httpd.server_address[1], flush=True)
httpd.serve_forever()
"#;

const HTTP_APP_NEW_FIXED: &str = r#"import http.server as srv, json as js

class TargetHandler(srv.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, fmt, *rest):
        return None
    def do_POST(self):
        size = int(self.headers.get("content-length", "0"))
        payload = js.loads(self.rfile.read(size).decode("utf-8"))
        token = str(payload.get("code", ""))
        matched = len(token) == 8 and token[:3] == "OK-"
        level = "gold" if (matched and token[-1] == "9") else "std"
        out = js.dumps({"valid": matched, "tier": level}).encode("utf-8")
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

httpd = srv.HTTPServer(("127.0.0.1", 0), TargetHandler)
print(httpd.server_address[1], flush=True)
httpd.serve_forever()
"#;

const HTTP_GEN: &str = r#"import json, os, random, sys
count = int(sys.argv[-1])
rng = random.Random(int(os.environ["ATA_SEED"]))
for i in range(count):
    suffix = "9" if i % 5 == 0 else str(rng.randint(0, 8))
    code = f"OK-{rng.randint(1000, 9999)}{suffix}"
    body = {
        "steps": [{
            "action": "request",
            "input": {"$map": [
                ["method", "POST"],
                ["path", "/check"],
                ["headers", {"$map": [["content-type", "application/json"]]}],
                ["body", {"$map": [["code", code]]}]
            ]}
        }],
        "points": {"done": {"after_step": 0, "components": ["result"]}}
    }
    print(json.dumps(body))
"#;

#[test]
fn custom_http_manifest_registers_generator_and_runs_it_in_final() {
    let project = Project::new();
    project.write("orig/app.py", HTTP_APP_OLD);
    project.write("port/app.py", HTTP_APP_NEW_BUGGY);
    project.write("http_gen.py", HTTP_GEN);
    project.write(
        "tool/ata-manifest.json",
        &serde_json::to_string_pretty(&json!({
            "schema": "urn:ata-protocol:schema:manifest:0",
            "name": "http-gen-test",
            "version": "0.1.0",
            "operations": {
                "discover": {
                    "mode": "own",
                    "command": ["ata", "operation", "discover"]
                }
            },
            "sources": {
                "http": {
                    "driver": {
                        "name": "http-sequence",
                        "version": "0.1.0",
                        "execution": "sequence",
                        "command": ["ata", "driver", "http-sequence"],
                        "files": [],
                        "slots": {
                            "app": "orig/app.py",
                            "launch": ["python3"],
                            "headers": ["content-type"],
                            "observations": ["result"]
                        },
                        "env": {"PYTHONDONTWRITEBYTECODE": "1"}
                    }
                }
            },
            "targets": {
                "port": {
                    "prepare": {
                        "mode": "own",
                        "command": ["ata", "operation", "prepare"],
                        "slots": {
                            "artifacts": {"app": "app.py"}
                        }
                    },
                    "driver": {
                        "name": "http-sequence",
                        "version": "0.1.0",
                        "execution": "sequence",
                        "command": ["ata", "driver", "http-sequence"],
                        "files": [],
                        "slots": {
                            "app": "app.py",
                            "launch": ["python3"],
                            "headers": ["content-type"],
                            "observations": ["result"]
                        },
                        "env": {"PYTHONDONTWRITEBYTECODE": "1"}
                    }
                }
            },
            "files": {
                "api-pool": "pool.jsonl"
            },
            "original_files": {
                "orig-app": "orig/app.py"
            },
            "scenario_pools": {
                "api": "api-pool"
            }
        }))
        .unwrap(),
    );
    project.write("tool/pool.jsonl", "");
    project.write(
        "seed.jsonl",
        &(json!({
            "steps": [{
                "action": "request",
                "input": {"$map": [
                    ["method", "POST"],
                    ["path", "/check"],
                    ["headers", {"$map": [["content-type", "application/json"]]}],
                    ["body", {"$map": [["code", "OK-12340"]]}]
                ]}
            }],
            "points": {"done": {"after_step": 0, "components": ["result"]}}
        })
        .to_string()
            + "\n"),
    );

    project.ata(
        &[
            "start",
            "--manifest",
            "tool/ata-manifest.json",
            "--workspace",
            "port",
            "--inputs",
            "seed.jsonl",
        ],
        0,
    );

    let saved = project.ata(&["add", "python3 http_gen.py", "--as", "generator"], 0);
    assert_eq!(saved["as"], "generator", "{saved}");
    assert_eq!(saved["next"], "ata --final api", "{saved}");

    // `ata diff` on a hand-written manifest continues comparing against the recording cleanly.
    project.ata(&["diff"], 0);

    // `ata --final` runs the HTTP generator in its own batch and catches the planted bug.
    let failed = project.ata(&["--final"], 1);
    let unit = &failed["units"][0];
    assert_eq!(unit["passed"], false, "{failed}");
    let origins: Vec<&str> = unit["independence"]["sealed"]["batches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["made_from"].as_str().unwrap())
        .collect();
    assert!(origins.contains(&"generator"), "{failed}");
    let gen_digest = unit["generators"][0]["digest"]
        .as_str()
        .expect("http generator digest");
    assert!(gen_digest.starts_with("sha256:"), "{gen_digest}");

    let revealed = revealed_batch(&project, unit["event"]["revealed_digest"].as_str().unwrap());
    assert!(
        revealed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["scenario"]["provenance"][0]["producer"]["digest"] == gen_digest),
        "expected HTTP generator digest in revealed batch"
    );

    // Fix the HTTP target and re-run `ata --final`.
    project.write("port/app.py", HTTP_APP_NEW_FIXED);
    let passed = project.ata(&["--final"], 0);
    assert_eq!(passed["units"][0]["passed"], true, "{passed}");
}
