use crate::{MANIFEST_FILE, Tool, wire};

use ata_types::json::serde_json::json;
use ata_types::scenario::Scenario;

mod context;
mod verifiers;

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
            manifest.0.driver_bindings(&manifest.0.port, None).unwrap(),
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
    let mut manifest = wire::parse(prototype.as_bytes()).unwrap();
    manifest["components"]["generators"] = json!({"extra": {
        "version":"1", "command":["python3", "discover.py"], "files":["discover"]
    }});
    std::fs::write(&path, manifest.to_string()).unwrap();
    let Err(error) = Tool::load(path, "textkit-pyo3".into()) else {
        panic!("manifest with unsupported generators was accepted");
    };
    assert!(
        error
            .message
            .contains("components.generators are not supported"),
        "{}",
        error.message
    );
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

#[test]
fn prepare_port_artifact_is_validated_and_bound_in_target_revision() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("out");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("a.bin"), b"artifact-a").unwrap();
    fs::write(out.join("b.bin"), b"artifact-b").unwrap();

    let path = temp.path().join(MANIFEST_FILE);
    let mut manifest =
        wire::parse(include_str!("../../../../tools/h11-calc/ata-tool.json").as_bytes()).unwrap();
    manifest["files"]["prep"] = json!("prep.py");
    manifest["operations"]["prepare"]["command"] = json!(["python3", "prep.py"]);
    for relative in manifest["files"].as_object().unwrap().values() {
        let rel = relative.as_str().unwrap();
        if !rel.starts_with("..") {
            let file = temp.path().join(rel);
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&file, b"stub").unwrap();
        }
    }
    manifest["files"]
        .as_object_mut()
        .unwrap()
        .retain(|_, v| !v.as_str().unwrap().starts_with(".."));
    // Point drivers/engine at the local stub file so target_revision can hash every bound file.
    manifest["components"]["drivers"]["original"]["files"] = json!(["prep"]);
    manifest["components"]["drivers"]["original"]["command"] = json!(["python3", "prep.py"]);
    manifest["components"]["drivers"]["port"]["files"] = json!(["prep"]);
    manifest["components"]["drivers"]["port"]["command"] = json!(["python3", "prep.py"]);
    manifest["components"]["drivers"]["port"]["slots"] = json!({"observations": ["result"]});
    manifest["components"]["drivers"]["original"]["slots"] = json!({"observations": ["result"]});
    manifest["components"]
        .as_object_mut()
        .unwrap()
        .remove("engine");
    manifest["components"]
        .as_object_mut()
        .unwrap()
        .remove("engines");
    fs::write(&path, manifest.to_string()).unwrap();

    let prep = temp.path().join("prep.py");
    let run_prepare = |reply: &str| {
        fs::write(
            &prep,
            format!("import sys; sys.stdin.read(); print({reply:?})\n"),
        )
        .unwrap();
        let tool = Tool::load(path.clone(), "h11-calc".into()).unwrap();
        tool.0.prepare(&json!({}), "calc").map(|prepared| {
            let rev = tool.0.target_revision(&out, &prepared).unwrap();
            (prepared.port_artifact, rev)
        })
    };

    let (none_port, rev_none) =
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"}}}"#).unwrap();
    assert_eq!(none_port, None);

    let (port_a, rev_a) =
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"},"port_artifact":"a"}}"#)
            .unwrap();
    assert_eq!(port_a.as_deref(), Some("a"));

    let (port_b, rev_b) =
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"},"port_artifact":"b"}}"#)
            .unwrap();
    assert_eq!(port_b.as_deref(), Some("b"));

    // Designating port_artifact binds `port-artifact` into the target revision.
    assert_ne!(rev_none, rev_a);
    assert_ne!(rev_a, rev_b);

    // Unknown or invalid port_artifact designations are refused.
    assert!(
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin"},"port_artifact":"missing"}}"#)
            .unwrap_err()
            .contains("does not name a prepared artifact")
    );
    assert!(
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin"},"port_artifact":"BAD NAME"}}"#)
            .unwrap_err()
            .contains("invalid prepare port_artifact name")
    );
}

/// The `inc` fixture manifest in a fresh directory with stub bytes for every bound file.
fn inc_fixture(
    edit: impl FnOnce(&mut ata_types::json::serde_json::Value),
) -> (tempfile::TempDir, Result<Tool, String>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for file in [
        "driver.py",
        "codecs/default.py",
        "pool.jsonl",
        "deps.lock",
        "src/subject.py",
    ] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file).unwrap();
    }
    let mut manifest = wire::parse(include_bytes!(
        "../../../testkit/fixtures/inc/ata-tool.json"
    ))
    .unwrap();
    manifest["lock_files"] = json!({"deps": "deps.lock"});
    edit(&mut manifest);
    let path = root.join(MANIFEST_FILE);
    std::fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "inc-fixture".into()).map_err(|err| err.message);
    (temp, tool)
}

#[test]
fn driver_inputs_are_passed_and_bound_and_slots_default_to_empty() {
    use super::PreparedOutput;

    let (temp, tool) = inc_fixture(|manifest| {
        let original = &mut manifest["components"]["drivers"]["original"];
        original.as_object_mut().unwrap().remove("slots");
        original["inputs"] = json!({"files": ["pool"]});
        manifest["components"]["drivers"]["port"]["inputs"] =
            json!({"lock_files": ["deps"], "artifacts": ["lib"]});
    });
    let tool = tool.unwrap();
    let root = temp.path().canonicalize().unwrap();
    let original = &tool.0.original;
    assert_eq!(original.slots, json!({}));
    let bindings = tool.0.driver_bindings(original, None).unwrap();
    let files = bindings["files"].as_object().unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["codec", "driver", "pool"]
    );
    assert_eq!(bindings["lock_files"], json!({}));

    // An input file is execution-affecting: its bytes bind the recorded revision.
    let before = tool.0.source_revision(&root, b"pool").unwrap();
    std::fs::write(temp.path().join("pool.jsonl"), "changed").unwrap();
    assert_ne!(tool.0.source_revision(&root, b"pool").unwrap(), before);

    // The port's input lock files resolve at load, its input artifacts in `out` after `prepare`.
    let out = root.join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(out.join("lib.so"), "lib").unwrap();
    let prepared = PreparedOutput {
        artifacts: [("lib".to_owned(), "lib.so".into())].into(),
        port_artifact: None,
    };
    let port = tool
        .0
        .driver_bindings(&tool.0.port, Some((&out, &prepared)))
        .unwrap();
    assert_eq!(
        port["lock_files"],
        json!({"deps": temp.path().join("deps.lock")})
    );
    assert_eq!(port["artifacts"], json!({"lib": out.join("lib.so")}));
    assert!(tool.0.driver_bindings(&tool.0.port, None).is_err());

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["components"]["drivers"]["original"]["inputs"] = json!({"artifacts": ["lib"]});
    });
    let err = tool.err().expect("original driver with input artifacts");
    assert!(
        err.contains("inputs cannot name prepared artifacts"),
        "{err}"
    );
}

#[test]
fn baseline_binds_original_lock_inputs_but_no_port_side_binding() {
    use ata_types::json::serde_json::Value;

    let original_lock = |manifest: &mut Value| {
        manifest["components"]["drivers"]["original"]["inputs"] = json!({"lock_files": ["deps"]});
    };
    let (temp, tool) = inc_fixture(original_lock);
    let tool = tool.unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bindings = tool.0.driver_bindings(&tool.0.original, None).unwrap();
    assert_eq!(
        bindings["lock_files"],
        json!({"deps": temp.path().join("deps.lock")})
    );
    let recorded = tool.0.source_revision(&root, b"pool").unwrap();

    // Port configuration, port inputs and port-only files change the manifest, not the baseline.
    let (port_temp, port_edited) = inc_fixture(|manifest| {
        original_lock(manifest);
        manifest["files"]["port-impl"] = json!("port.py");
        let port = &mut manifest["components"]["drivers"]["port"];
        port["slots"]["import_root"] = json!("other");
        port["files"] = json!(["driver", "codec", "port-impl"]);
        port["inputs"] = json!({"lock_files": ["deps"]});
    });
    let port_edited = port_edited.unwrap();
    assert_ne!(port_edited.0.canonical_digest, tool.0.canonical_digest);
    let port_root = port_temp.path().canonicalize().unwrap();
    assert_eq!(
        port_edited.0.source_revision(&port_root, b"pool").unwrap(),
        recorded
    );

    // The original's dependency lock is a recording input: changing it invalidates the baseline.
    std::fs::write(temp.path().join("deps.lock"), "upgraded").unwrap();
    assert_ne!(tool.0.source_revision(&root, b"pool").unwrap(), recorded);
}

#[test]
fn source_side_id_is_opaque_and_named_in_the_identity() {
    use ata_types::protocol::SourceRole;

    let (temp, tool) = inc_fixture(|_| ());
    let source = tool.unwrap().source(crate::ToolSession {
        root: temp.path().to_owned(),
        out: temp.path().join("out"),
        original: "legacy-py".into(),
        target: "rust".into(),
    });
    assert_eq!(source.identity().role, "legacy-py");
}

#[test]
fn unimplemented_operations_are_refused_not_ignored() {
    for operation in ["diagnose", "switch"] {
        let (_temp, tool) = inc_fixture(|manifest| {
            manifest["operations"][operation] =
                json!({"mode": "own", "command": ["python3", "operation.py", operation]});
        });
        let err = tool
            .err()
            .expect("manifest with an unimplemented operation");
        assert!(
            err.contains(&format!("operation {operation:?} is not implemented")),
            "{err}"
        );
    }
}

#[test]
fn refine_composes_every_operation_and_checks_the_default_stage() {
    const BASE: &str =
        "import json, sys\nsys.stdin.read()\nprint(json.dumps({'ok': {'units': [sys.argv[1]]}}))\n";
    // The refinement sees the validated default output and replaces it.
    const REFINE: &str = "import json, sys\nrequest = json.load(sys.stdin)\nassert request['default_output'] == {'units': ['inc']}\nprint(json.dumps({'ok': {'units': []}}))\n";
    let (temp, tool) = inc_fixture(|manifest| {
        manifest["files"]["base"] = json!("base.py");
        manifest["files"]["refine"] = json!("refine.py");
        manifest["operations"]["discover"] = json!({
            "mode": "refine", "base": ["python3", "base.py", "inc"], "command": ["python3", "refine.py"],
        });
    });
    std::fs::write(temp.path().join("base.py"), BASE).unwrap();
    std::fs::write(temp.path().join("refine.py"), REFINE).unwrap();
    let tool = tool.unwrap();
    assert_eq!(tool.0.discover(&json!({})).unwrap(), json!({"units": []}));

    // An invalid default output fails before the refinement runs.
    let (temp, tool) = inc_fixture(|manifest| {
        manifest["files"]["base"] = json!("base.py");
        manifest["files"]["refine"] = json!("refine.py");
        manifest["operations"]["discover"] = json!({
            "mode": "refine", "base": ["python3", "base.py", "nope"], "command": ["python3", "refine.py"],
        });
    });
    std::fs::write(temp.path().join("base.py"), BASE).unwrap();
    std::fs::write(
        temp.path().join("refine.py"),
        "raise SystemExit('refinement ran')\n",
    )
    .unwrap();
    let err = tool.unwrap().0.discover(&json!({})).unwrap_err();
    assert!(err.contains("no scenario pool for unit \"nope\""), "{err}");

    // `append` stays a context-only refinement.
    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["operations"]["discover"] = json!({
            "mode": "refine", "base": ["python3", "operation.py", "discover"], "append": "deps.lock",
        });
    });
    let err = tool.err().expect("append on discover");
    assert!(
        err.contains("discover operation: unexpected member \"append\""),
        "{err}"
    );
}
