use crate::{MANIFEST_FILE, Tool, wire};

use ata_types::json::serde_json::json;

#[test]
fn binding_refuses_declared_components_the_engine_cannot_run() {
    let prototype = include_str!("../../../../tools/textkit-pyo3/ata-tool.json");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    for kind in ["generators", "verifiers"] {
        let mut manifest = wire::parse(prototype.as_bytes()).unwrap();
        manifest["components"][kind] = json!({"extra": {
            "version":"1", "command":["python3", "discover.py"], "files":["discover"]
        }});
        std::fs::write(&path, manifest.to_string()).unwrap();
        let Err(error) = Tool::load(path.clone(), "textkit-pyo3".into()) else {
            panic!("manifest with unsupported {kind} was accepted");
        };
        assert!(
            error
                .message
                .contains(&format!("components.{kind} are not supported")),
            "{}",
            error.message
        );
    }
}

#[test]
fn driver_bindings_resolve_only_the_driver_files() {
    let prototype = include_str!("../../../../tools/textkit-pyo3/ata-tool.json");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    std::fs::write(&path, prototype).unwrap();
    let tool = Tool::load(path.clone(), "textkit-pyo3".into()).unwrap();
    let driver = &tool.0.original;
    assert_eq!(driver.slots["value_codec"], "rust-anything-codec");
    let files = driver.bindings["files"].as_object().unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["default-codec", "python-function", "rust-anything-codec"]
    );
    assert_eq!(
        files["rust-anything-codec"],
        json!(
            temp.path()
                .join("../../drivers/python-function/codecs/rust_anything.py")
        )
    );
    assert_eq!(driver.bindings["lock_files"], json!({}));
    assert_eq!(driver.bindings["artifacts"], json!({}));

    let mut manifest = wire::parse(prototype.as_bytes()).unwrap();
    manifest["components"]["drivers"]["port"]["slots"]["value_codec"] = json!("textkit-pool");
    std::fs::write(&path, manifest.to_string()).unwrap();
    let Err(error) = Tool::load(path, "textkit-pyo3".into()) else {
        panic!("value_codec naming a file outside the driver files was accepted");
    };
    assert!(
        error
            .message
            .contains("value_codec refers to unbound driver file"),
        "{}",
        error.message
    );
}

#[test]
fn oversized_plan_reply_terminates_the_command() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    fs::write(
        &path,
        include_str!("../../../../tools/h11-calc/ata-tool.json"),
    )
    .unwrap();
    let tool = Tool::load(path, "h11-calc".into()).unwrap();
    let plan = temp.path().join("plan.py");
    let limit = crate::contribution::MAX_REPLY_BYTES;
    let script = |extra| {
        format!(
            r#"
import pathlib, sys, time
sys.stdin.read()
reply = b'{{"ok":{{"text":["plan"]}}}}'
sys.stdout.buffer.write(reply + b" " * ({limit} + {extra} - len(reply)))
sys.stdout.buffer.flush()
if {extra}:
    time.sleep(2)
    pathlib.Path("finished").touch()
"#
        )
    };
    fs::write(&plan, script(0)).unwrap();
    assert_eq!(
        tool.0.plan(&json!({}), "calc").unwrap(),
        json!({"text": ["plan"]})
    );
    fs::write(plan, script(1)).unwrap();
    assert_eq!(
        tool.0.plan(&json!({}), "calc").unwrap_err(),
        format!("plan: command reply exceeds {limit} bytes"),
    );
    assert!(!temp.path().join("finished").exists());
}
