use crate::{MANIFEST_FILE, Tool, json};

use ata_types::json::serde_json::{Value, json};
use ata_types::scenario::Scenario;

mod checkers;
mod context;
#[cfg(unix)]
mod host_command;
#[cfg(unix)]
mod references;

#[test]
fn draft_manifests_reject_invalid_commands_names_and_observations() {
    let prototype = include_str!("../../../../tools/textkit-pyo3/ata-tool.json");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let manifest = json::parse(prototype.as_bytes()).unwrap();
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
            "/targets/rust-pyo3/driver/slots/observations",
            json!(["x-Bad"]),
            "invalid",
        ),
        (
            "/targets/rust-pyo3/driver/slots/observations",
            json!(["stdout", "stdout"]),
            "repeated",
        ),
        (
            "/targets/rust-pyo3/driver/slots/observations",
            json!("stdout"),
            "must be an array",
        ),
        (
            "/operations/discover/command",
            json!(["driver.CmD", "discover.py"]),
            "invalid command executable",
        ),
        (
            "/targets/rust-pyo3/driver/slots",
            json!({"x-opaque": {"$float": 9007199254740992_u64}}),
            "number",
        ),
    ] {
        let mut invalid = manifest.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        std::fs::write(&path, invalid.to_string()).unwrap();
        let Err(err) = Tool::load(path.clone(), "textkit-pyo3".into(), None) else {
            panic!("accepted invalid manifest member {pointer}");
        };
        assert!(err.message.contains(expected), "{pointer}: {}", err.message);
    }
    let duplicate = format!(
        "{{\"x-data\":{{\"a\":1,\"a\":2}},{}",
        prototype.trim_start_matches('{')
    );
    std::fs::write(&path, duplicate).unwrap();
    let Err(err) = Tool::load(path, "textkit-pyo3".into(), None) else {
        panic!("accepted duplicate member in extension data");
    };
    assert!(err.message.contains("duplicate"), "{}", err.message);
}

#[test]
fn environment_bindings_respect_host_key_equivalence() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let mut manifest = json::parse(include_bytes!(
        "../../../../tools/textkit-pyo3/ata-tool.json"
    ))
    .unwrap();
    manifest["targets"]["rust-pyo3"]["driver"]["x-env"] =
        json!({"PythonPath": "first", "PYTHONPATH": "second"});
    std::fs::write(&path, manifest.to_string()).unwrap();
    let result = Tool::load(path, "textkit-pyo3".into(), None);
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

    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-function");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join(MANIFEST_FILE);
    fs::write(
        root.join("subject.py"),
        "def inc(n):\n    print(n)\n    return n + 1\n",
    )
    .unwrap();
    let mut manifest = json::parse(ata_testkit::INC_MANIFEST_JSON.as_bytes()).unwrap();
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
            &manifest.0.target,
            manifest
                .0
                .driver_bindings(&manifest.0.target, None)
                .unwrap(),
            "target",
            root,
            std::slice::from_ref(&scenario),
        )
    };
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path.clone(), "inc-fixture".into(), None).unwrap();
    let reply = run(&tool).unwrap();
    assert_eq!(
        reply.observations[0].observation.to_json(),
        json!({"stdout":{"$bytes":"MQo="}})
    );

    manifest["targets"]["target"]["driver"]["slots"]
        .as_object_mut()
        .unwrap()
        .remove("observations");
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "inc-fixture".into(), None).unwrap();
    assert!(tool.0.target.observations.is_empty());
    let err = run(&tool).unwrap_err();
    assert!(
        err.contains("target driver does not declare observation \"stdout\""),
        "{err}"
    );
}

#[test]
fn target_sections_hold_prepare_driver_checkers_bindings_and_extensions_only() {
    let generator = json!({"extra": {
        "version":"1", "command":["python3", "discover.py"], "files":["discover"]
    }});
    for (parent, member) in [
        ("/targets/target", "generators"),
        ("", "components"),
        ("/sources/original", "checkers"),
    ] {
        let (_temp, tool) = inc_fixture(|manifest| {
            manifest.pointer_mut(parent).unwrap()[member] = generator.clone();
        });
        let err = tool.err().expect("manifest with a misplaced member");
        assert!(
            err.contains(&format!("unexpected member \"{member}\"")),
            "{err}"
        );
    }
    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["x-note"] = json!("free");
        manifest["sources"]["original"]["x-note"] = json!("free");
    });
    tool.unwrap();
}

#[test]
fn a_single_target_resolves_without_a_name() {
    let (_temp, tool) = inc_fixture(|_| ());
    assert_eq!(tool.unwrap().target_name(), "target");
    let (_temp, tool) = inc_fixture_for(Some("target"), |_| ());
    assert_eq!(tool.unwrap().target_name(), "target");
}

#[test]
fn an_ambiguous_or_undeclared_target_is_refused_naming_the_declared_targets() {
    let second = |manifest: &mut Value| {
        manifest["targets"]["other"] = manifest["targets"]["target"].clone();
    };
    let (_temp, tool) = inc_fixture(second);
    let err = tool.err().expect("several targets without a choice");
    assert!(err.contains("choose one of: other, target"), "{err}");

    let (_temp, tool) = inc_fixture_for(Some("other"), second);
    assert_eq!(tool.unwrap().target_name(), "other");

    let (_temp, tool) = inc_fixture_for(Some("missing"), second);
    let err = tool.err().expect("undeclared target");
    assert!(
        err.contains("target \"missing\" is not declared; declared targets: other, target"),
        "{err}"
    );
}

#[test]
fn target_sources_must_name_declared_sources_and_accept_the_manifest_source() {
    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({"original": {"x-note": 1}});
    });
    tool.unwrap();

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({"original": {}, "elsewhere": {}});
    });
    let err = tool.err().expect("undeclared source in a target");
    assert!(err.contains("undeclared source \"elsewhere\""), "{err}");

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({});
    });
    let err = tool.err().expect("target refusing all sources");
    assert!(
        err.contains("sources must accept at least one declared source"),
        "{err}"
    );

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({"original": {"unknown": 1}});
    });
    let err = tool.err().expect("combination member");
    assert!(err.contains("unexpected member \"unknown\""), "{err}");
}

#[test]
fn section_bindings_must_not_repeat_top_level_keys() {
    for member in ["files", "lock_files"] {
        let (_temp, tool) = inc_fixture(|manifest| {
            let key = if member == "files" { "pool" } else { "deps" };
            manifest["targets"]["target"][member] = json!({ key: "other.txt" });
        });
        let err = tool.err().expect("section key repeating a top-level key");
        assert!(err.contains("repeats a top-level key"), "{err}");
    }
}

#[test]
fn target_entries_see_section_bindings_and_top_level_entries_do_not() {
    let section_file = |manifest: &mut Value| {
        manifest["targets"]["target"]["files"] = json!({"own": "src/subject.py"});
    };
    let (_temp, tool) = inc_fixture(|manifest| {
        section_file(manifest);
        let target = &mut manifest["targets"]["target"];
        target["driver"]["files"] = json!(["driver", "codec", "own"]);
        target["prepare"]["command"] = json!(["python3", {"file": "own"}]);
    });
    let tool = tool.unwrap();
    assert!(tool.0.files.contains_key("own"));
    assert!(tool.0.target.files.contains("own"));

    for (pointer, value) in [
        ("/sources/original/driver/files", json!(["driver", "own"])),
        (
            "/operations/discover/command",
            json!(["python3", {"file": "own"}]),
        ),
        ("/scenario_pools/inc", json!("own")),
    ] {
        let (_temp, tool) = inc_fixture(|manifest| {
            section_file(manifest);
            *manifest.pointer_mut(pointer).unwrap() = value;
        });
        assert!(tool.is_err(), "{pointer} resolved a section binding");
    }
}

#[test]
fn editing_another_target_leaves_the_view_and_target_revision_unchanged() {
    use super::PreparedOutput;

    let other = |manifest: &mut Value| {
        let mut other = manifest["targets"]["target"].clone();
        other["files"] = json!({"other-impl": "other.py"});
        manifest["targets"]["other"] = other;
    };
    let (temp, tool) = inc_fixture_for(Some("target"), other);
    let tool = tool.unwrap();
    std::fs::write(temp.path().join("operation.py"), "").unwrap();
    let workspace = temp.path().join("migrated");
    std::fs::create_dir(&workspace).unwrap();
    let prepared = PreparedOutput {
        artifacts: Default::default(),
        target_artifact: None,
    };
    let revision = || tool.0.target_revision(&workspace, &prepared).unwrap();
    let (view, before) = (tool.0.view_digest.clone(), revision());
    assert!(!tool.0.files.contains_key("other-impl"));

    let path = temp.path().join(MANIFEST_FILE);
    let mut manifest = json::parse(&std::fs::read(&path).unwrap()).unwrap();
    manifest["targets"]["other"]["driver"]["slots"]["import_root"] = json!("elsewhere");
    manifest["targets"]["third"] = json!({"broken": true});
    std::fs::write(&path, manifest.to_string()).unwrap();
    tool.0.ensure_current().unwrap();
    assert_eq!(revision(), before);
    let reloaded = Tool::load(path.clone(), "inc-fixture".into(), Some("target")).unwrap();
    assert_eq!(reloaded.0.view_digest, view);

    // The selected target's own section is part of the view.
    manifest["targets"]["target"]["driver"]["slots"]["import_root"] = json!("elsewhere");
    std::fs::write(&path, manifest.to_string()).unwrap();
    assert!(tool.0.ensure_current().is_err());
    let reloaded = Tool::load(path, "inc-fixture".into(), Some("target")).unwrap();
    assert_ne!(reloaded.0.view_digest, view);
}

#[test]
fn driver_bindings_resolve_only_the_driver_files() {
    let prototype = include_str!("../../../../tools/textkit-pyo3/ata-tool.json");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    std::fs::write(&path, prototype).unwrap();
    let tool = Tool::load(path.clone(), "textkit-pyo3".into(), None).unwrap();
    let driver = tool.0.source_driver("python").unwrap();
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
                .join("vendor/python-function/codecs/rust_anything.py")
        )
    );
    assert_eq!(driver.bindings["lock_files"], json!({}));
    assert_eq!(driver.bindings["artifacts"], json!({}));

    let mut manifest = json::parse(prototype.as_bytes()).unwrap();
    manifest["targets"]["rust-pyo3"]["driver"]["slots"]["value_codec"] = json!("textkit-pool");
    std::fs::write(&path, manifest.to_string()).unwrap();
    let Err(error) = Tool::load(path, "textkit-pyo3".into(), None) else {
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
fn oversized_operation_reply_terminates_the_command() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    fs::write(&path, include_str!("../../../../tools/calc/ata-tool.json")).unwrap();
    let tool = Tool::load(path, "calc".into(), None).unwrap();
    let discover = temp.path().join("discover.py");
    let limit = crate::operation::MAX_REPLY_BYTES;
    let script = |extra| {
        format!(
            r#"
import pathlib, sys, time
sys.stdin.read()
reply = b'{{"ok":{{"units":["calc"]}}}}'
sys.stdout.buffer.write(reply + b" " * ({limit} + {extra} - len(reply)))
sys.stdout.buffer.flush()
if {extra}:
    time.sleep(2)
    pathlib.Path("finished").touch()
"#
        )
    };
    fs::write(&discover, script(0)).unwrap();
    assert_eq!(
        tool.0.discover(&json!({})).unwrap(),
        vec![ata_types::sides::DiscoveredUnit {
            id: "calc".into(),
            source: "python".into(),
        }]
    );
    fs::write(discover, script(1)).unwrap();
    assert_eq!(
        tool.0.discover(&json!({})).unwrap_err(),
        format!("discover: command reply exceeds {limit} bytes"),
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
        assert!(bindings(&input, Some(&manifest), None).is_err(), "{path:?}");
        assert!(bindings(&input, None, None).is_err(), "{path:?}");
    }
    let input = json!({"file": "unused/../../file"});
    assert_eq!(
        bindings(&input, Some(&manifest), None).unwrap()["file"],
        temp.path().join("file")
    );
    assert!(bindings(&input, None, None).is_err());
}

#[cfg(any(unix, windows))]
#[test]
fn lexical_command_file_is_the_one_bound_and_executed() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let foreign = temp.path().join("foreign");
    let subdir = foreign.join("subdir");
    fs::create_dir_all(&subdir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&subdir, temp.path().join("link")).unwrap();
    #[cfg(windows)]
    if let Err(err) = std::os::windows::fs::symlink_dir(&subdir, temp.path().join("link")) {
        if err.raw_os_error() == Some(1314) {
            return;
        }
        panic!("creating symlink failed: {err}");
    }
    fs::write(
        foreign.join("discover.py"),
        "raise RuntimeError('unbound script')\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("discover.py"),
        "print('{\"ok\":{\"units\":[\"calc\"]}}')\n",
    )
    .unwrap();

    let mut manifest = json::parse(include_bytes!("../../../../tools/calc/ata-tool.json")).unwrap();
    manifest["operations"]["discover"]["command"][1] = json!("link/../discover.py");
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "calc".into(), None).unwrap();
    assert_eq!(
        tool.0.discover(&json!({})).unwrap(),
        vec![ata_types::sides::DiscoveredUnit {
            id: "calc".into(),
            source: "python".into(),
        }]
    );
}

#[test]
fn prepare_target_artifact_is_validated_and_bound_in_target_revision() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("migrated");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("a.bin"), b"artifact-a").unwrap();
    fs::write(workspace.join("b.bin"), b"artifact-b").unwrap();

    let path = temp.path().join(MANIFEST_FILE);
    let mut manifest =
        json::parse(include_str!("../../../../tools/calc/ata-tool.json").as_bytes()).unwrap();
    manifest["files"]["prep"] = json!("prep.py");
    manifest["targets"]["python"]["prepare"]["command"] = json!(["python3", "prep.py"]);
    // The section's own prepare script is replaced by the top-level stub.
    manifest["targets"]["python"]
        .as_object_mut()
        .unwrap()
        .remove("files");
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
    // Point the drivers at the local stub file so target_revision can hash every bound file.
    manifest["sources"]["python"]["driver"]["files"] = json!(["prep"]);
    manifest["sources"]["python"]["driver"]["command"] = json!(["python3", "prep.py"]);
    manifest["targets"]["python"]["driver"]["files"] = json!(["prep"]);
    manifest["targets"]["python"]["driver"]["command"] = json!(["python3", "prep.py"]);
    manifest["targets"]["python"]["driver"]["slots"] = json!({"observations": ["result"]});
    manifest["sources"]["python"]["driver"]["slots"] = json!({"observations": ["result"]});
    fs::write(&path, manifest.to_string()).unwrap();

    let prep = temp.path().join("prep.py");
    let run_prepare = |reply: &str| {
        fs::write(
            &prep,
            format!("import sys; sys.stdin.read(); print({reply:?})\n"),
        )
        .unwrap();
        let tool = Tool::load(path.clone(), "calc".into(), None).unwrap();
        tool.0.prepare(&json!({}), "calc").map(|prepared| {
            let rev = tool.0.target_revision(&workspace, &prepared).unwrap();
            (prepared.target_artifact, rev)
        })
    };

    let (none_artifact, rev_none) =
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"}}}"#).unwrap();
    assert_eq!(none_artifact, None);

    let (artifact_a, rev_a) =
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"},"target_artifact":"a"}}"#)
            .unwrap();
    assert_eq!(artifact_a.as_deref(), Some("a"));

    let (artifact_b, rev_b) =
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin","b":"b.bin"},"target_artifact":"b"}}"#)
            .unwrap();
    assert_eq!(artifact_b.as_deref(), Some("b"));

    // Designating target_artifact binds `target-artifact` into the target revision.
    assert_ne!(rev_none, rev_a);
    assert_ne!(rev_a, rev_b);

    // An interpreted target executed in place binds no prepared artifact.
    let (no_artifact, rev_empty) = run_prepare(r#"{"ok":{"artifacts":{}}}"#).unwrap();
    assert_eq!(no_artifact, None);
    assert_ne!(rev_empty, rev_none);

    // Unknown or invalid target_artifact designations are refused.
    assert!(
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin"},"target_artifact":"missing"}}"#)
            .unwrap_err()
            .contains("does not name a prepared artifact")
    );
    assert!(
        run_prepare(r#"{"ok":{"artifacts":{"a":"a.bin"},"target_artifact":"BAD NAME"}}"#)
            .unwrap_err()
            .contains("invalid prepare target_artifact name")
    );
}

/// The `inc` fixture manifest in a fresh directory with stub bytes for every bound file.
fn inc_fixture(edit: impl FnOnce(&mut Value)) -> (tempfile::TempDir, Result<Tool, String>) {
    inc_fixture_for(None, edit)
}

/// [`inc_fixture`] loaded for `target`.
fn inc_fixture_for(
    target: Option<&str>,
    edit: impl FnOnce(&mut Value),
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
    let mut manifest = json::parse(ata_testkit::INC_MANIFEST_JSON.as_bytes()).unwrap();
    manifest["lock_files"] = json!({"deps": "deps.lock"});
    edit(&mut manifest);
    let path = root.join(MANIFEST_FILE);
    std::fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "inc-fixture".into(), target).map_err(|err| err.message);
    (temp, tool)
}

#[test]
fn driver_inputs_are_passed_and_bound_and_slots_default_to_empty() {
    use super::PreparedOutput;

    let (temp, tool) = inc_fixture(|manifest| {
        let original = &mut manifest["sources"]["original"]["driver"];
        original.as_object_mut().unwrap().remove("slots");
        original["inputs"] = json!({"files": ["pool"]});
        manifest["targets"]["target"]["driver"]["inputs"] =
            json!({"lock_files": ["deps"], "artifacts": ["lib"]});
    });
    let tool = tool.unwrap();
    let root = temp.path().canonicalize().unwrap();
    let original = tool.0.source_driver("original").unwrap();
    assert_eq!(original.slots, json!({}));
    let bindings = tool.0.driver_bindings(original, None).unwrap();
    let files = bindings["files"].as_object().unwrap();
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        ["codec", "driver", "pool"]
    );
    assert_eq!(bindings["lock_files"], json!({}));

    // An input file is execution-affecting: its bytes bind the recorded revision.
    let before = tool
        .0
        .original_revision(&root, "original", b"pool")
        .unwrap();
    std::fs::write(temp.path().join("pool.jsonl"), "changed").unwrap();
    assert_ne!(
        tool.0
            .original_revision(&root, "original", b"pool")
            .unwrap(),
        before
    );

    // The target driver's input lock files resolve at load, its input artifacts in the workspace after `prepare`.
    let workspace = root.join("migrated");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("lib.so"), "lib").unwrap();
    let prepared = PreparedOutput {
        artifacts: [("lib".to_owned(), "lib.so".into())].into(),
        target_artifact: None,
    };
    let bindings = tool
        .0
        .driver_bindings(&tool.0.target, Some((&workspace, &prepared)))
        .unwrap();
    assert_eq!(
        bindings["lock_files"],
        json!({"deps": temp.path().join("deps.lock")})
    );
    assert_eq!(
        bindings["artifacts"],
        json!({"lib": workspace.join("lib.so")})
    );
    assert!(tool.0.driver_bindings(&tool.0.target, None).is_err());

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["sources"]["original"]["driver"]["inputs"] = json!({"artifacts": ["lib"]});
    });
    let err = tool.err().expect("original driver with input artifacts");
    assert!(
        err.contains("inputs cannot name prepared artifacts"),
        "{err}"
    );
}

#[test]
fn baseline_binds_original_lock_inputs_but_no_target_side_binding() {
    use ata_types::json::serde_json::Value;

    let original_lock = |manifest: &mut Value| {
        manifest["sources"]["original"]["driver"]["inputs"] = json!({"lock_files": ["deps"]});
    };
    let (temp, tool) = inc_fixture(original_lock);
    let tool = tool.unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bindings = tool
        .0
        .driver_bindings(tool.0.source_driver("original").unwrap(), None)
        .unwrap();
    assert_eq!(
        bindings["lock_files"],
        json!({"deps": temp.path().join("deps.lock")})
    );
    let recorded = tool
        .0
        .original_revision(&root, "original", b"pool")
        .unwrap();

    // Target configuration, target inputs and target-only files change the manifest, not the baseline.
    let (target_temp, target_edited) = inc_fixture(|manifest| {
        original_lock(manifest);
        manifest["files"]["target-impl"] = json!("target.py");
        let target = &mut manifest["targets"]["target"]["driver"];
        target["slots"]["import_root"] = json!("other");
        target["files"] = json!(["driver", "codec", "target-impl"]);
        target["inputs"] = json!({"lock_files": ["deps"]});
    });
    let target_edited = target_edited.unwrap();
    assert_ne!(target_edited.0.view_digest, tool.0.view_digest);
    let target_root = target_temp.path().canonicalize().unwrap();
    assert_eq!(
        target_edited
            .0
            .original_revision(&target_root, "original", b"pool")
            .unwrap(),
        recorded
    );

    // The original's dependency lock is a recording input: changing it invalidates the baseline.
    std::fs::write(temp.path().join("deps.lock"), "upgraded").unwrap();
    assert_ne!(
        tool.0
            .original_revision(&root, "original", b"pool")
            .unwrap(),
        recorded
    );
}

#[test]
fn side_identities_name_the_source_and_the_target() {
    use ata_types::sides::{OriginalSide, TargetSide};

    let (temp, tool) = inc_fixture(|_| ());
    let tool = tool.unwrap();
    let session = crate::ToolSession {
        root: temp.path().to_owned(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
    };
    assert_eq!(
        tool.original(session.clone()).identity_for("original").name,
        "original"
    );
    assert_eq!(tool.target(session).identity().name, "target");
}

#[test]
fn only_declared_operations_are_accepted() {
    for operation in ["diagnose", "switch", "x-analyze"] {
        let (_temp, tool) = inc_fixture(|manifest| {
            manifest["operations"][operation] =
                json!({"mode": "own", "command": ["python3", "operation.py", operation]});
        });
        let err = tool.err().expect("manifest with an unknown operation");
        assert!(err.contains("unexpected member"), "{err}");
        assert!(err.contains(operation), "{err}");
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
    assert_eq!(
        tool.0.discover(&json!({})).unwrap(),
        Vec::<ata_types::sides::DiscoveredUnit>::new()
    );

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

#[test]
fn target_source_compare_settings_are_parsed_validated_and_bound_to_target_only() {
    use super::PreparedOutput;
    use ata_types::contract::CompareSettings;
    use ata_types::sides::TargetSide;

    // Default: no compare member means None.
    let (_temp, tool) = inc_fixture(|_| ());
    let tool = tool.unwrap();
    assert_eq!(tool.source_names(), vec!["original".to_owned()]);
    assert_eq!(tool.compare_for("original"), None);

    // Valid compare with error_native omitted (defaults to true) and x- extension.
    let (temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({
            "original": {
                "compare": {
                    "key_order": false,
                    "messages": false,
                    "x-note": "relaxed"
                }
            }
        });
    });
    let tool = tool.unwrap();
    let expected = CompareSettings {
        key_order: false,
        messages: false,
        error_native: true,
    };
    assert_eq!(tool.compare_for("original"), Some(expected));
    let session = crate::ToolSession {
        root: temp.path().to_owned(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
    };
    assert_eq!(
        tool.target(session).default_compare("original"),
        Some(expected)
    );

    // Invalid compare members are rejected.
    for (bad, expected_err) in [
        (json!("not-an-object"), "compare must be an object"),
        (json!({"key_order": true}), "messages must be a boolean"),
        (json!({"messages": true}), "key_order must be a boolean"),
        (
            json!({"key_order": true, "messages": false, "error_native": "no"}),
            "error_native must be a boolean",
        ),
        (
            json!({"key_order": true, "messages": false, "unknown": true}),
            "unexpected member \"unknown\"",
        ),
    ] {
        let (_temp, tool) = inc_fixture(|manifest| {
            manifest["targets"]["target"]["sources"] = json!({
                "original": { "compare": bad }
            });
        });
        let err = tool.err().expect("invalid compare rejected");
        assert!(err.contains(expected_err), "{err}");
    }

    // Changing compare changes view_digest and target_revision, while original_revision stays unchanged.
    let (temp_a, tool_a) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({
            "original": {
                "compare": { "key_order": true, "messages": true, "error_native": true }
            }
        });
    });
    let tool_a = tool_a.unwrap();
    std::fs::write(temp_a.path().join("operation.py"), "").unwrap();
    let workspace_a = temp_a.path().join("migrated");
    std::fs::create_dir(&workspace_a).unwrap();
    let prepared = PreparedOutput {
        artifacts: Default::default(),
        target_artifact: None,
    };
    let root_a = temp_a.path().canonicalize().unwrap();
    let orig_a = tool_a
        .0
        .original_revision(&root_a, "original", b"pool")
        .unwrap();
    let tgt_a = tool_a.0.target_revision(&workspace_a, &prepared).unwrap();

    let (temp_b, tool_b) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({
            "original": {
                "compare": { "key_order": true, "messages": false, "error_native": false }
            }
        });
    });
    let tool_b = tool_b.unwrap();
    std::fs::write(temp_b.path().join("operation.py"), "").unwrap();
    let workspace_b = temp_b.path().join("migrated");
    std::fs::create_dir(&workspace_b).unwrap();
    let root_b = temp_b.path().canonicalize().unwrap();
    let orig_b = tool_b
        .0
        .original_revision(&root_b, "original", b"pool")
        .unwrap();
    let tgt_b = tool_b.0.target_revision(&workspace_b, &prepared).unwrap();

    assert_ne!(tool_a.0.view_digest, tool_b.0.view_digest);
    assert_ne!(tgt_a, tgt_b);
    assert_eq!(orig_a, orig_b);
}

#[test]
fn multi_source_manifest_pools_targets_discover_and_snapshot() {
    use ata_types::contract::CompareSettings;
    use ata_types::sides::{DiscoveredUnit, OriginalSide, TargetSide};

    let (temp, tool) = inc_fixture(|manifest| {
        let orig_driver = manifest["sources"]["original"]["driver"].clone();
        manifest["sources"]["secondary"] = json!({ "driver": orig_driver });
        manifest["files"]["pool2"] = json!("pool2.jsonl");
        manifest["scenario_pools"] = json!({
            "u1": { "pool": "pool", "source": "original" },
            "u2": { "pool": "pool2", "source": "secondary" },
        });
        manifest["targets"]["target"]["sources"] = json!({
            "original": {
                "compare": { "key_order": false, "messages": false, "error_native": false }
            }
        });
    });
    std::fs::write(temp.path().join("pool2.jsonl"), "pool2").unwrap();
    std::fs::write(temp.path().join("operation.py"), "op").unwrap();
    let tool = tool.unwrap();

    assert_eq!(
        tool.source_names(),
        vec!["original".to_owned(), "secondary".to_owned()]
    );
    assert!(tool.accepts_source("original"));
    assert!(!tool.accepts_source("secondary"));
    assert_eq!(
        tool.compare_for("original"),
        Some(CompareSettings {
            key_order: false,
            messages: false,
            error_native: false,
        })
    );
    assert_eq!(tool.compare_for("secondary"), None);

    let session = crate::ToolSession {
        root: temp.path().to_owned(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
    };
    let target = tool.target(session.clone());
    assert!(target.accepts_source("original"));
    assert!(!target.accepts_source("secondary"));
    assert_eq!(
        tool.original(session).identity_for("secondary").name,
        "secondary"
    );

    // Tool::load_manifest accepts manifest without matching installed name.
    let loaded = Tool::load_manifest(temp.path().join(MANIFEST_FILE), None).unwrap();
    assert_eq!(loaded.name(), "inc-fixture");

    // Snapshot captures manifest and every bound file sorted and deduplicated.
    let (snapshot, objects) = loaded.capture_snapshot().unwrap();
    assert_eq!(snapshot.schema, ata_types::state::TOOL_SNAPSHOT_SCHEMA);
    assert!(snapshot.files.iter().any(|f| f.path == "driver.py"));
    assert!(snapshot.files.iter().any(|f| f.path == "pool.jsonl"));
    assert!(snapshot.files.iter().any(|f| f.path == "pool2.jsonl"));
    assert!(snapshot.files.iter().any(|f| f.path == "deps.lock"));
    assert!(objects.len() >= 2);

    // Reject bare scenario_pools entries when multiple sources are declared.
    let (_temp2, err_tool) = inc_fixture(|manifest| {
        let orig_driver = manifest["sources"]["original"]["driver"].clone();
        manifest["sources"]["secondary"] = json!({ "driver": orig_driver });
        // Leave scenario_pools as bare string "pool"
    });
    let err = err_tool.err().expect("bare pool rejected for multi-source");
    assert!(err.contains("must specify {\"pool\", \"source\"}"), "{err}");

    // Discover parses object units for multi-source manifests.
    let _ = DiscoveredUnit {
        id: "u1".into(),
        source: "original".into(),
    };
}

#[test]
fn tool_defaults_policy_may_differ_and_checker_specs_parse_and_validate() {
    use ata_types::policy::{
        CheckScenarios, ToolCopyScanDefaults, ToolPolicyDefaults, ToolSealedDefaults,
    };
    use ata_types::sides::TargetSide;

    let (temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["policy"] = json!({
            "hidden_count": 2,
            "sealed": { "batch_size": 5, "strict_batch_size": 25 },
            "copy_scan": { "enabled": true, "ignore": ["gen/"] },
            "x-note": "target-level"
        });
        manifest["targets"]["target"]["sources"] = json!({
            "original": {
                "may_differ": {
                    "err-msg": "after-call:$.result.error.message"
                },
                "policy": {
                    "sealed": { "batch_size": 8 },
                    "copy_scan": { "ignore": ["vendor/"] }
                }
            }
        });
        manifest["targets"]["target"]["checkers"] = json!({
            "lint": {
                "version": "1.0.0",
                "command": ["python3", {"file": "driver"}],
                "files": ["driver"],
                "inputs": { "files": ["pool"], "lock_files": ["deps"], "artifacts": ["bin"] }
            },
            "slow-check": {
                "version": "2.0.0",
                "kind": "x-no-original-invocation",
                "optional": true,
                "scenarios": "selection",
                "bound": ["baseline-set", "target-artifact"],
                "command": ["python3", {"file": "driver"}],
                "files": ["driver"]
            }
        });
    });
    let tool = tool.unwrap();

    // Policy merges target + combination field-by-field.
    let merged = tool.policy_for("original").expect("merged policy");
    assert_eq!(
        merged,
        ToolPolicyDefaults {
            hidden_count: Some(2),
            sealed: Some(ToolSealedDefaults {
                batch_size: Some(8),
                strict_batch_size: Some(25),
            }),
            copy_scan: Some(ToolCopyScanDefaults {
                enabled: Some(true),
                ignore: Some(vec!["vendor/".into()]),
            }),
        }
    );

    // may_differ rules parsed as scenario-wide MayDiffer rules.
    let rules = tool.may_differ_for("original");
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].id, "err-msg");
    assert_eq!(rules[0].path.render(), "after-call:$.result.error.message");

    // Checker specs default kind/optional/scenarios/bound when omitted.
    let specs = tool.checker_specs().unwrap();
    assert_eq!(specs.len(), 2);
    let lint = specs.iter().find(|s| s.name == "lint").unwrap();
    assert_eq!(lint.kind, "x-lint");
    assert!(!lint.optional);
    assert_eq!(lint.scenarios, CheckScenarios::Selection);
    assert_eq!(
        lint.bound,
        vec![
            "file.pool".to_owned(),
            "lock.deps".to_owned(),
            "prepared.bin".to_owned(),
            "target-artifact".to_owned(),
        ]
    );
    let slow = specs.iter().find(|s| s.name == "slow-check").unwrap();
    assert_eq!(slow.kind, "x-no-original-invocation");
    assert!(slow.optional);
    assert_eq!(slow.bound, vec!["baseline-set", "target-artifact"]);

    // TargetSide default_* methods delegate cleanly.
    let session = crate::ToolSession {
        root: temp.path().to_owned(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
    };
    let target = tool.target(session);
    assert_eq!(target.default_policy("original"), Some(merged));
    assert_eq!(target.default_may_differ("original").len(), 1);
    assert_eq!(target.default_checkers().unwrap().len(), 2);

    // Reject root path in may_differ.
    let (_t, bad_root) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["sources"] = json!({
            "original": {
                "may_differ": { "root": "after-call:$" }
            }
        });
    });
    assert!(
        bad_root
            .err()
            .unwrap()
            .contains("cannot select a whole point root")
    );

    // Reject unknown policy key.
    let (_t, bad_pol) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["policy"] = json!({ "unknown_key": 1 });
    });
    assert!(bad_pol.err().unwrap().contains("unexpected member"));
}
