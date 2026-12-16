use std::fs;

use ata_types::json::serde_json::{Value as Json, json};

use super::{discover, prepare};
use crate::MANIFEST_FILE;

fn bytes(request: &Json) -> Vec<u8> {
    request.to_string().into_bytes()
}

fn code(reply: &Json) -> &str {
    reply["error"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
}

#[test]
fn discover_lists_the_scenario_pool_units() {
    let temp = tempfile::tempdir().unwrap();
    let request = bytes(&json!({"operation": "discover", "session": {}, "slots": {}}));
    assert_eq!(code(&discover(&request, temp.path())), "invalid_manifest");

    let manifest = temp.path().join(MANIFEST_FILE);
    fs::write(
        &manifest,
        r#"{"scenario_pools": {"b": "pool-b", "a": "pool-a"}}"#,
    )
    .unwrap();
    assert_eq!(
        discover(&request, temp.path()),
        json!({"ok": {"units": ["a", "b"]}})
    );
    let prepare_request = bytes(&json!({"operation": "prepare", "session": {}}));
    assert_eq!(
        code(&discover(&prepare_request, temp.path())),
        "invalid_request"
    );

    fs::write(&manifest, r#"{"scenario_pools": []}"#).unwrap();
    assert_eq!(code(&discover(&request, temp.path())), "invalid_manifest");
}

#[test]
fn prepare_binds_declared_artifacts_after_the_build_step() {
    let workspace = tempfile::tempdir().unwrap();
    let request = |slots: Json| {
        prepare(&bytes(&json!({
            "operation": "prepare",
            "unit": "unit",
            "session": {"workspace": workspace.path().to_str().unwrap()},
            "slots": slots,
        })))
    };
    // An interpreted target executed in place: nothing to build, nothing bound.
    assert_eq!(request(json!({})), json!({"ok": {"artifacts": {}}}));

    let build = json!(["python3", "-c", "open('out.bin', 'w').write('built')"]);
    assert_eq!(
        request(json!({
            "build": build,
            "artifacts": {"target": "out.bin"},
            "target_artifact": "target",
        })),
        json!({"ok": {"artifacts": {"target": "out.bin"}, "target_artifact": "target"}})
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join("out.bin")).unwrap(),
        "built"
    );

    let failing = json!(["python3", "-c", "raise SystemExit(3)"]);
    let reply = request(json!({"build": failing, "artifacts": {"target": "out.bin"}}));
    assert_eq!(code(&reply), "build_failed");
    for (slots, expected) in [
        (json!({"build": ["./build.sh"]}), "invalid_slots"),
        (json!({"build": []}), "invalid_slots"),
        (json!({"build": "make"}), "invalid_slots"),
        (json!({"artifact": {"target": "out.bin"}}), "invalid_slots"),
        (
            json!({"build": ["ata-no-such-build-command"]}),
            "build_failed",
        ),
    ] {
        assert_eq!(code(&request(slots.clone())), expected, "{slots}");
    }
}

#[test]
fn prepare_passes_slots_env_to_build_and_rejects_invalid_env() {
    let workspace = tempfile::tempdir().unwrap();
    let request = |slots: Json| {
        prepare(&bytes(&json!({
            "operation": "prepare",
            "unit": "unit",
            "session": {"workspace": workspace.path().to_str().unwrap()},
            "slots": slots,
        })))
    };

    let build = json!([
        "python3",
        "-c",
        "import os; open('env.txt', 'w').write(os.environ['ATA_PREPARE_TEST'])"
    ]);
    assert_eq!(
        request(json!({
            "build": build,
            "env": {"ATA_PREPARE_TEST": "configured-value"},
            "artifacts": {"out": "env.txt"},
        })),
        json!({"ok": {"artifacts": {"out": "env.txt"}}})
    );
    assert_eq!(
        fs::read_to_string(workspace.path().join("env.txt")).unwrap(),
        "configured-value"
    );

    for slots in [
        json!({"env": "not-an-object"}),
        json!({"env": {"": "empty-key"}}),
        json!({"env": {"BAD=KEY": "val"}}),
        json!({"env": {"BAD\0KEY": "val"}}),
        json!({"env": {"KEY": "bad\0val"}}),
        json!({"env": {"KEY": 123}}),
    ] {
        assert_eq!(code(&request(slots.clone())), "invalid_slots", "{slots}");
    }
}

#[test]
fn prepare_refuses_a_request_without_an_absolute_workspace() {
    for request in [
        json!({"operation": "prepare", "session": {"workspace": "relative"}}),
        json!({"operation": "prepare", "session": {}}),
        json!({"operation": "discover", "session": {"workspace": "/"}}),
    ] {
        assert_eq!(
            code(&prepare(&bytes(&request))),
            "invalid_request",
            "{request}"
        );
    }
    assert_eq!(code(&prepare(b"not json")), "invalid_request");
}
