use crate::{MANIFEST_FILE, Tool, wire};

use ata_types::json::serde_json::json;
use ata_types::scenario::Scenario;

mod context;

#[test]
fn draft_manifests_reject_invalid_commands_names_and_observations() {
    let prototype = include_str!("../../../../tools/textkit-pyo3/ata-tool.json");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let manifest = wire::parse(prototype.as_bytes()).unwrap();
    for (pointer, value, expected) in [
        (
            "/operations/discover/command",
            json!([]),
            "must have an executable",
        ),
        (
            "/name",
            json!("../textkit-pyo3"),
            "must match the installed name",
        ),
        (
            "/components/drivers/port/slots/observations",
            json!(["x-Bad"]),
            "invalid",
        ),
        (
            "/components/drivers/port/slots/observations",
            json!(["stdout", "stdout"]),
            "repeated",
        ),
        (
            "/components/drivers/port/slots/observations",
            json!("stdout"),
            "must be an array",
        ),
        (
            "/operations/discover/command",
            json!(["driver.CmD", "discover.py"]),
            "invalid command executable",
        ),
        (
            "/components/drivers/port/slots",
            json!({"x-opaque": {"$float": 9007199254740992_u64}}),
            "number",
        ),
    ] {
        let mut invalid = manifest.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        std::fs::write(&path, invalid.to_string()).unwrap();
        let Err(err) = Tool::load(path.clone(), "textkit-pyo3".into()) else {
            panic!("accepted invalid manifest member {pointer}");
        };
        assert!(err.message.contains(expected), "{pointer}: {}", err.message);
    }
    let duplicate = format!(
        "{{\"x-data\":{{\"a\":1,\"a\":2}},{}",
        prototype.trim_start_matches('{')
    );
    std::fs::write(&path, duplicate).unwrap();
    let Err(err) = Tool::load(path, "textkit-pyo3".into()) else {
        panic!("accepted duplicate member in extension data");
    };
    assert!(err.message.contains("duplicate"), "{}", err.message);
}

#[test]
fn environment_bindings_respect_host_key_equivalence() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let mut manifest = wire::parse(include_bytes!(
        "../../../../tools/textkit-pyo3/ata-tool.json"
    ))
    .unwrap();
    manifest["components"]["drivers"]["port"]["x-env"] =
        json!({"PythonPath": "first", "PYTHONPATH": "second"});
    std::fs::write(&path, manifest.to_string()).unwrap();
    let result = Tool::load(path, "textkit-pyo3".into());
    if cfg!(windows) {
        let Err(err) = result else {
            panic!("accepted two bindings for one Windows environment variable");
        };
        assert!(err.message.contains("duplicate"), "{}", err.message);
    } else {
        assert!(result.is_ok());
    }
}

#[test]
fn omitted_observations_do_not_grant_capabilities_advertised_by_the_driver() {
    use std::{fs, path::Path};

    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../drivers/python-function");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join(MANIFEST_FILE);
    fs::write(
        root.join("subject.py"),
        "def inc(n):\n    print(n)\n    return n + 1\n",
    )
    .unwrap();
    let mut manifest = wire::parse(include_bytes!(
        "../../../testkit/fixtures/inc/ata-tool.json"
    ))
    .unwrap();
    fs::create_dir(root.join("codecs")).unwrap();
    for file in ["driver.py", "codecs/default.py"] {
        fs::copy(driver.join(file), root.join(file)).unwrap();
    }
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["stdout"]}},
    }))
    .unwrap();
    let run = |manifest: &Tool| {
        crate::execute(
            &manifest.0,
            &manifest.0.port,
            "port",
            root,
            std::slice::from_ref(&scenario),
        )
    };
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path.clone(), "inc-fixture".into()).unwrap();
    let reply = run(&tool).unwrap();
    assert_eq!(
        reply.observations[0].observation.to_json(),
        json!({"stdout":{"$bytes":"MQo="}})
    );

    manifest["components"]["drivers"]["port"]["slots"]
        .as_object_mut()
        .unwrap()
        .remove("observations");
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "inc-fixture".into()).unwrap();
    assert!(tool.0.port.observations.is_empty());
    let err = run(&tool).unwrap_err();
    assert!(
        err.contains("port driver does not declare observation \"stdout\""),
        "{err}"
    );
}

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
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("drivers/python-function/codecs/rust_anything.py")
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

#[test]
fn manifest_and_prepare_paths_reject_nonportable_spellings() {
    use super::bindings;

    let temp = tempfile::tempdir().unwrap();
    let manifest = temp.path().join("tool");
    for path in [
        "", "/file", "./file", "a//file", "a/./file", "a/", r"a\file", "C:file", "a/\0",
    ] {
        let input = json!({"file": path});
        assert!(bindings(&input, Some(&manifest)).is_err(), "{path:?}");
        assert!(bindings(&input, None).is_err(), "{path:?}");
    }
    let input = json!({"file": "unused/../../file"});
    assert_eq!(
        bindings(&input, Some(&manifest)).unwrap()["file"],
        temp.path().join("file")
    );
    assert!(bindings(&input, None).is_err());
}

#[cfg(unix)]
#[test]
fn lexical_command_file_is_the_one_bound_and_executed() {
    use std::{fs, os::unix::fs::symlink};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let foreign = temp.path().join("foreign");
    let subdir = foreign.join("subdir");
    fs::create_dir_all(&subdir).unwrap();
    symlink(subdir, temp.path().join("link")).unwrap();
    fs::write(
        foreign.join("plan.py"),
        "raise RuntimeError('unbound script')\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("plan.py"),
        "print('{\"ok\":{\"text\":[\"bound\"]}}')\n",
    )
    .unwrap();

    let mut manifest =
        wire::parse(include_bytes!("../../../../tools/h11-calc/ata-tool.json")).unwrap();
    manifest["operations"]["plan"]["command"][1] = json!("link/../plan.py");
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "h11-calc".into()).unwrap();
    assert_eq!(
        tool.0.plan(&json!({}), "calc").unwrap(),
        json!({"text": ["bound"]})
    );
}
