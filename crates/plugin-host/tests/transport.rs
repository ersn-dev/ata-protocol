//! Fail-closed transport behavior with controlled peer processes.
#![cfg(unix)]

use std::{fs, path::Path, time::Duration};

use ata_plugin_host::{Manifest, Plugin};
use ata_types::protocol::SourceRole as _;
use serde_json::json;

const START: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocol":"ata-plugin/0","name":"peer","version":"1","roles":[{"id":"src","role":"source","lang":"test"}]}}"#;

fn manifest(script: &str, arg: &Path) -> Manifest {
    // The test chooses a shell as its peer executable; the host invokes its argv directly.
    json!({"schema":"urn:ata-protocol:schema:plugin:0","name":"peer","version":"1",
        "command":["/bin/sh","-c",script,"peer",arg],
        "roles":[{"id":"src","role":"source","lang":"test"}]})
    .to_string()
    .parse()
    .unwrap()
}

#[test]
fn transport_faults_close_an_initialized_session() {
    let root = tempfile::tempdir().unwrap();
    for (body, expected) in [
        ("IFS= read -r blocked", "timed out"),
        ("exit 0", "EOF"),
        (
            "printf '%s' '{\"jsonrpc\":\"2.0\",\"id\":2}'",
            "unterminated",
        ),
        (
            r#"printf '%s\n' '{"jsonrpc":"2.0","id":99,"result":{"revision":"r"}}'"#,
            "reply id",
        ),
        (
            r#"printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"revision":"r","revision":"s"}}'"#,
            "duplicate",
        ),
        (
            r#"printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"wrong":"r"}}'"#,
            "missing member",
        ),
    ] {
        let script =
            format!("IFS= read -r init\nprintf '%s\\n' '{START}'\nIFS= read -r call\n{body}");
        let path = root.path().to_owned();
        let plugin = Plugin::spawn_with_timeout(
            manifest(&script, &path),
            path.clone(),
            Duration::from_millis(500),
        )
        .unwrap();
        let mut source = plugin.source("src".into(), path).unwrap();
        let failure = source.revision("u".into()).unwrap_err();
        assert!(failure.message.contains(expected), "{body}: {failure:?}");
        let closed = source.revision("u".into()).unwrap_err();
        assert!(closed.message.contains("session is closed"), "{closed:?}");
    }
}

#[test]
fn initialize_must_agree_with_the_manifest() {
    let root = tempfile::tempdir().unwrap();
    for (reply, expected) in [
        (
            START.replace("ata-plugin/0", "ata-plugin/9"),
            "offered protocol",
        ),
        (
            START.replace("\"lang\":\"test\"", "\"lang\":\"different\""),
            "differ from the manifest",
        ),
    ] {
        let script = format!("IFS= read -r line\nprintf '%s\\n' '{reply}'");
        let result = Plugin::spawn_with_timeout(
            manifest(&script, root.path()),
            root.path().to_owned(),
            Duration::from_secs(2),
        );
        match result {
            Err(err) => assert!(err.message.contains(expected), "{err:?}"),
            Ok(_) => panic!("accepted mismatched initialization reply"),
        }
    }
}

#[test]
fn last_bound_role_sends_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("shutdown marker");
    let script = format!(
        r#"
IFS= read -r begin
printf '%s\n' '{START}'
IFS= read -r request
case "$request" in
  *'"method":"shutdown"'*) printf '%s' 'clean' > "$1" ;;
  *) exit 1 ;;
esac
printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":null}}'
"#
    );
    let plugin = Plugin::spawn_with_timeout(
        manifest(&script, &marker),
        root.path().to_owned(),
        Duration::from_secs(2),
    )
    .unwrap();
    let role = plugin.source("src".into(), root.path().to_owned()).unwrap();
    drop(plugin);
    assert!(!marker.exists());
    drop(role);
    assert_eq!(fs::read_to_string(marker).unwrap(), "clean");
}
