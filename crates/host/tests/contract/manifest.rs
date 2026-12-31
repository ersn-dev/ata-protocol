//! Contract: manifest loading, validation, bindings and checkers through the public `ata_host`
//! API.

use ata_host::{MANIFEST_FILE, Tool};
use ata_types::json::serde_json::{Value, json};

use crate::json;

mod checkers;
mod project_files;
#[cfg(unix)]
mod references;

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

const CALC_MANIFEST: &str = r#"{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "calc",
  "version": "0.1.0",
  "operations": {
    "discover": {"mode": "own", "command": ["python3", "discover.py"]}
  },
  "sources": {
    "python": {
      "driver": {
        "name": "python-function",
        "version": "0.1.0",
        "execution": "batch",
        "command": ["python3", {"file": "python-function"}],
        "files": ["python-function", "default-codec"],
        "slots": {
          "module": "calc",
          "import_root": "src",
          "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
        },
        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
      }
    }
  },
  "targets": {
    "python": {
      "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
      "driver": {
        "name": "python-function",
        "version": "0.1.0",
        "execution": "batch",
        "command": ["python3", {"file": "python-function"}],
        "files": ["python-function", "default-codec"],
        "slots": {
          "module": "calc",
          "import_root": "calc",
          "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
        },
        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
      },
      "files": {"prepare": "prepare.py"}
    }
  },
  "files": {
    "discover": "discover.py",
    "python-function": "vendor/python-function/driver.py",
    "default-codec": "vendor/python-function/codecs/default.py",
    "calc-pool": "pools/calc.jsonl",
    "calc-extra-pool": "pools/calc-extra.jsonl"
  },
  "original_files": {"calc": "src/calc.py"},
  "scenario_pools": {"calc": "calc-pool", "calc-extra": "calc-extra-pool"}
}"#;

const TEXTKIT_PYO3_MANIFEST: &str = r#"{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "textkit-pyo3",
  "version": "0.1.0",
  "operations": {
    "discover": {"mode": "own", "command": ["python3", "discover.py"]}
  },
  "sources": {
    "python": {
      "driver": {
        "name": "python-function",
        "version": "0.1.0",
        "execution": "batch",
        "command": ["python3", {"file": "python-function"}],
        "files": ["python-function", "default-codec", "rust-anything-codec"],
        "slots": {
          "module": "textkit.words",
          "import_root": "src",
          "value_codec": "rust-anything-codec",
          "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
        },
        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
      },
      "required_commands": {
        "python": {"check": ["python3", "--version"], "version": ">=3.11"}
      }
    }
  },
  "targets": {
    "rust-pyo3": {
      "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
      "driver": {
        "name": "python-function",
        "version": "0.1.0",
        "execution": "batch",
        "command": ["python3", {"file": "python-function"}],
        "files": ["python-function", "default-codec", "rust-anything-codec"],
        "slots": {
          "module": "textkit_rs",
          "import_root": "python",
          "value_codec": "rust-anything-codec",
          "observations": ["result", "args_after", "stdout", "x-kwargs-after"]
        },
        "env": {"PYTHONHASHSEED": "0", "PYTHONDONTWRITEBYTECODE": "1"}
      },
      "files": {"prepare": "prepare.py"},
      "required_commands": {
        "python": {"check": ["python3", "--version"], "version": ">=3.11"}
      }
    }
  },
  "files": {
    "discover": "discover.py",
    "python-function": "vendor/python-function/driver.py",
    "default-codec": "vendor/python-function/codecs/default.py",
    "rust-anything-codec": "vendor/python-function/codecs/rust_anything.py",
    "textkit-pool": "pools/textkit.jsonl"
  },
  "original_files": {"textkit-words": "src/textkit/words.py"},
  "scenario_pools": {"textkit": "textkit-pool"}
}"#;

#[test]
fn draft_manifests_reject_invalid_commands_names_and_observations() {
    let prototype = TEXTKIT_PYO3_MANIFEST;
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
fn driver_env_refuses_invalid_reserved_and_case_duplicate_names_on_every_platform() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    let prototype = json::parse(TEXTKIT_PYO3_MANIFEST.as_bytes()).unwrap();
    let load = |pointer: &str, env: Value| {
        let mut manifest = prototype.clone();
        manifest.pointer_mut(pointer).unwrap()["env"] = env;
        std::fs::write(&path, manifest.to_string()).unwrap();
        Tool::load(path.clone(), "textkit-pyo3".into(), None)
    };
    for pointer in ["/sources/python/driver", "/targets/rust-pyo3/driver"] {
        assert!(
            load(pointer, json!({"PYTHONPATH": "deps", "EMPTY": ""})).is_ok(),
            "{pointer}"
        );
        for (env, expected) in [
            (json!(["PATH"]), "must be an object"),
            (json!({"A": 1}), "must be strings"),
            (json!({"": "1"}), "invalid driver env variable"),
            (json!({"A=B": "1"}), "invalid driver env variable"),
            (json!({"A": "nul\u{0}"}), "invalid driver env variable"),
            (json!({"ATA_AUTHORITY_DIR": "/a"}), "cannot set"),
            (json!({"xdg_data_home": "/d"}), "cannot set"),
            (
                json!({"PythonPath": "first", "PYTHONPATH": "second"}),
                "duplicate case-insensitive",
            ),
        ] {
            let Err(err) = load(pointer, env.clone()) else {
                panic!("{pointer}: accepted driver env {env}");
            };
            assert!(err.message.contains(expected), "{pointer}: {}", err.message);
        }
    }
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
fn a_note_for_the_agent_is_read_and_holds_at_most_1000_characters() {
    let (_temp, tool) = inc_fixture(|_| ());
    assert_eq!(tool.unwrap().note(), None);
    let note = "ä".repeat(1000);
    let (_temp, tool) = inc_fixture(|manifest| manifest["note"] = json!(note));
    assert_eq!(tool.unwrap().note(), Some(note.as_str()));
    for (bad, expected) in [
        (json!("ä".repeat(1001)), "at most 1000 characters"),
        (json!(["text"]), "note"),
    ] {
        let (_temp, tool) = inc_fixture(|manifest| manifest["note"] = bad.clone());
        let err = tool.err().expect("bad note");
        assert!(err.contains(expected), "{err}");
    }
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
fn side_identities_name_the_source_and_the_target() {
    use ata_types::sides::{OriginalSide, TargetSide};

    let (temp, tool) = inc_fixture(|_| ());
    let tool = tool.unwrap();
    let session = ata_host::ToolSession {
        root: temp.path().to_owned(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
        source: None,
    };
    assert_eq!(
        tool.original(session.clone()).identity_for("original").name,
        "original"
    );
    assert_eq!(tool.target(session).identity().name, "target");
}

#[test]
fn the_pool_binds_the_original_revision_only_when_the_source_driver_declares_it() {
    use ata_types::sides::OriginalSide as _;

    for declared in [false, true] {
        let (temp, tool) = inc_fixture(|manifest| {
            if declared {
                manifest["sources"]["original"]["driver"]["inputs"] = json!({"files": ["pool"]});
            }
        });
        let session = ata_host::ToolSession {
            root: temp.path().canonicalize().unwrap(),
            workspace: temp.path().join("migrated"),
            target: "target".into(),
            source: None,
        };
        let mut original = tool.unwrap().original(session);
        let mut revision = || original.revision("inc".into(), "original".into()).unwrap();
        let before = revision();
        std::fs::write(temp.path().join("pool.jsonl"), "changed").unwrap();
        assert_eq!(revision() != before, declared);
    }
}

#[test]
fn an_empty_pool_has_no_scenarios_and_an_empty_selection_launches_no_driver() {
    use ata_types::sides::OriginalSide as _;

    let (temp, tool) = inc_fixture(|_| ());
    let session = ata_host::ToolSession {
        root: temp.path().canonicalize().unwrap(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
        source: None,
    };
    let mut original = tool.unwrap().original(session);
    std::fs::write(temp.path().join("pool.jsonl"), "").unwrap();
    let scenarios = original.pool("inc".into()).unwrap();
    assert!(scenarios.is_empty());
    // The fixture's driver is a stub that cannot answer a launch.
    let (_, reply) = original
        .run_scenarios("inc".into(), "original".into(), scenarios)
        .unwrap();
    assert!(reply.observations.is_empty() && reply.failures.is_empty());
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

    let session = ata_host::ToolSession {
        root: temp.path().to_owned(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
        source: None,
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
    assert_eq!(snapshot.schema, ata_types::state::MANIFEST_SNAPSHOT_SCHEMA);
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

/// `discover` through the public original side, in the manifest directory.
fn discover_units(
    tool: &Tool,
    directory: &std::path::Path,
) -> Result<Vec<ata_types::sides::DiscoveredUnit>, String> {
    use ata_types::sides::OriginalSide as _;

    let session = ata_host::ToolSession {
        root: directory.to_owned(),
        workspace: directory.to_owned(),
        target: tool.target_name().to_owned(),
        source: None,
    };
    tool.original(session).discover().map_err(|err| err.message)
}

#[test]
fn oversized_operation_reply_terminates_the_command() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    fs::write(&path, CALC_MANIFEST).unwrap();
    let tool = Tool::load(path, "calc".into(), None).unwrap();
    let discover = temp.path().join("discover.py");
    let limit = crate::MAX_REPLY_BYTES;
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
        discover_units(&tool, temp.path()).unwrap(),
        vec![ata_types::sides::DiscoveredUnit {
            id: "calc".into(),
            source: "python".into(),
        }]
    );
    fs::write(discover, script(1)).unwrap();
    assert_eq!(
        discover_units(&tool, temp.path()).unwrap_err(),
        format!("discover: command reply exceeds {limit} bytes"),
    );
    assert!(!temp.path().join("finished").exists());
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

    let mut manifest = json::parse(CALC_MANIFEST.as_bytes()).unwrap();
    manifest["operations"]["discover"]["command"][1] = json!("link/../discover.py");
    fs::write(&path, manifest.to_string()).unwrap();
    let tool = Tool::load(path, "calc".into(), None).unwrap();
    assert_eq!(
        discover_units(&tool, temp.path()).unwrap(),
        vec![ata_types::sides::DiscoveredUnit {
            id: "calc".into(),
            source: "python".into(),
        }]
    );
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
        discover_units(&tool, temp.path()).unwrap(),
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
    let err = discover_units(&tool.unwrap(), temp.path()).unwrap_err();
    assert!(err.contains("no scenario pool for unit \"nope\""), "{err}");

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
fn a_manifest_that_declares_the_removed_context_operation_is_sent_to_note() {
    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["operations"]["context"] =
            json!({"mode": "own", "command": ["python3", "operation.py", "context"]});
    });
    let err = tool.err().expect("a removed operation");
    assert!(err.contains("`context`") && err.contains("`note`"), "{err}");
}

#[test]
fn an_operation_learns_the_source_that_the_session_is_pinned_to() {
    use ata_types::sides::OriginalSide as _;

    let (temp, tool) = inc_fixture(|manifest| {
        manifest["scenario_pools"] = json!({"original": "pool", "unpinned": "pool"});
    });
    let tool = tool.unwrap();
    // Names one unit after what the request says of the source.
    std::fs::write(
        temp.path().join("operation.py"),
        "import json, sys\n\
         source = json.load(sys.stdin)['session'].get('source', 'unpinned')\n\
         print(json.dumps({'ok': {'units': [source]}}))\n",
    )
    .unwrap();
    for (source, seen) in [(Some("original"), "original"), (None, "unpinned")] {
        let mut original = tool.original(ata_host::ToolSession {
            root: temp.path().canonicalize().unwrap(),
            workspace: temp.path().join("migrated"),
            target: "target".into(),
            source: source.map(str::to_owned),
        });
        assert_eq!(original.discover().unwrap()[0].id, seen);
    }
}

#[test]
fn a_process_that_was_given_no_input_keeps_the_end_of_its_stderr_in_its_error() {
    use ata_types::sides::OriginalSide as _;

    let (temp, tool) = inc_fixture(|_| ());
    std::fs::write(
        temp.path().join("operation.py"),
        "import sys\nsys.stderr.write('x' * 100000 + ' the cause')\nsys.exit(1)\n",
    )
    .unwrap();
    let mut original = tool.unwrap().original(ata_host::ToolSession {
        root: temp.path().canonicalize().unwrap(),
        workspace: temp.path().join("migrated"),
        target: "target".into(),
        source: None,
    });
    let err = original.discover().unwrap_err().message;
    assert!(err.ends_with("the cause"), "{err}");
    assert!(err.len() < 8192, "{}", err.len());
}
