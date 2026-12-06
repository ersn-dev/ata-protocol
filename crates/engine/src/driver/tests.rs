use std::{fs, path::Path, process::Stdio};

use super::*;

fn python(script: &Path) -> Command {
    let mut command = Command::new("python3");
    command
        .arg(script)
        .env("PYTHONHASHSEED", "0")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

#[test]
fn real_driver_executes_a_batch_after_an_rpc_error() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../drivers/python-function");
    let mut client = Client::start(&mut python(&root.join("driver.py"))).unwrap();
    client
        .initialize(
            "original",
            &root,
            json!({
                "module":"textkit.words", "import_root":"tests/fixtures/textkit/src",
                "value_codec":"default-codec"
            }),
            json!({
                "files": {
                    "python-function": root.join("driver.py"),
                    "default-codec": root.join("codecs/default.py")
                },
                "lock_files": {}, "artifacts": {}
            }),
            "python-function",
            "0.1.0",
            "batch",
            &["result".to_owned()],
        )
        .unwrap();
    let err = client
        .call("execute", json!({"scenarios": true}), Ok)
        .unwrap_err();
    assert!(err.contains("RPC error -32602"), "{err}");
    let sid = format!("sha256:{}", "0".repeat(64));
    let absent = format!("sha256:{}", "1".repeat(64));
    let result = client.call("execute", json!({"scenarios":[
        {"scenario_id":sid, "body": {
            "steps":[{"action":"call","input":{"$map":[["fn","slugify"],["args",["Hello WORLD"]],["kwargs",{"$map":[["max_length",5]]}]]}}],
            "points":{"after-call":{"after_step":0,"components":["result"]}}
        }},
        {"scenario_id":absent, "body": {
            "steps":[{"action":"call","input":{"$map":[["fn","not_an_export"],["args",[]]]}}],
            "points":{"after-call":{"after_step":0,"components":["result"]}}
        }}
    ]}), Ok).unwrap();
    assert_eq!(
        result["observations"],
        json!([{
            "schema":"urn:ata-protocol:schema:scenario:draft-0", "scenario_id":sid,
            "point":"after-call", "observation":{"result":{"ok":"hello"}}
        }])
    );
    assert_eq!(result["failures"][0]["scenario_id"], absent);
    assert!(
        result["failures"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("not_an_export")
    );
    client.finish().unwrap();
}

#[test]
fn malformed_replies_end_the_driver_session() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("invalid_reply.py");
    fs::write(
        &script,
        r#"
import sys

sys.stdin.readline()
mode = sys.argv[1]
if mode == 'wrong-id':
    print('{"jsonrpc":"2.0","id":2,"result":null}', flush=True)
elif mode == 'malformed':
    print('{unterminated', flush=True)
elif mode == 'duplicate':
    print('{"jsonrpc":"2.0","id":1,"id":1,"result":null}', flush=True)
elif mode == 'partial-eof':
    print('{"jsonrpc":"2.0","id":1,"result":null}', end='', flush=True)
if mode not in ('eof', 'partial-eof'):
    sys.stdin.readline()
"#,
    )
    .unwrap();
    for (mode, message) in [
        ("wrong-id", "reply id does not match request id 1"),
        ("malformed", "invalid driver reply"),
        ("duplicate", "duplicate"),
        ("eof", "EOF reading driver reply"),
        ("partial-eof", "EOF in unterminated driver reply"),
    ] {
        let mut client = Client::start(python(&script).arg(mode)).unwrap();
        let err = client.call("initialize", json!({}), Ok).unwrap_err();
        assert!(err.contains(message), "{mode}: {err}");
        let err = client.call("execute", json!({}), Ok).unwrap_err();
        assert!(err.contains("driver session has closed"), "{mode}: {err}");
    }
}
