//! Command references (tool protocol §2.2, §2.4, §5.3): `{"file": key}` names a bound file
//! and `{"artifact": key}` a prepared artifact that the target driver launches directly.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path};

use ata_types::{
    json::serde_json::{Value as Json, json},
    scenario::Scenario,
    sides::TargetSide as _,
};

use super::inc_fixture;
use crate::ToolSession;

#[test]
fn a_file_reference_keeps_the_baseline_when_the_file_moves() {
    let revision = |driver: &str, command: Json| {
        let (temp, tool) = inc_fixture(|manifest| {
            manifest["files"]["driver"] = json!(driver);
            for driver in ["/sources/original/driver", "/targets/target/driver"] {
                manifest.pointer_mut(driver).unwrap()["command"] = command.clone();
            }
        });
        // `inc_fixture` writes each file's name as its bytes: keep the driver's bytes as it moves.
        let path = temp.path().join(driver);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "driver.py").unwrap();
        let root = temp.path().canonicalize().unwrap();
        tool.unwrap()
            .0
            .original_revision(&root, "original", b"pool")
            .unwrap()
    };
    let reference = json!(["python3", {"file": "driver"}]);
    assert_eq!(
        revision("driver.py", reference.clone()),
        revision("vendor/driver.py", reference)
    );
    // A path spelling is part of the declared entry, so moving the file changes the baseline.
    assert_ne!(
        revision("driver.py", json!(["python3", "driver.py"])),
        revision("vendor/driver.py", json!(["python3", "vendor/driver.py"]))
    );
}

#[test]
fn only_the_target_driver_references_prepared_artifacts() {
    let (_temp, tool) = inc_fixture(|manifest| {
        let original = &mut manifest["sources"]["original"]["driver"];
        original["command"] = json!([{"artifact": "lib"}]);
        original["inputs"] = json!({"artifacts": ["lib"]});
    });
    let err = tool.err().expect("original driver launching an artifact");
    assert!(
        err.contains("inputs cannot name prepared artifacts"),
        "{err}"
    );

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["checkers"] = json!({"lint": {
            "version": "1", "command": [{"artifact": "lib"}], "files": ["driver"],
            "inputs": {"artifacts": ["lib"]},
        }});
    });
    let err = tool.err().expect("checker launching an artifact");
    assert!(err.contains("only the target driver"), "{err}");

    let (_temp, tool) = inc_fixture(|manifest| {
        manifest["targets"]["target"]["driver"]["command"] = json!([{"artifact": "lib"}]);
    });
    let err = tool.err().expect("artifact outside the driver inputs");
    assert!(err.contains("names no input artifact"), "{err}");
}

#[test]
fn an_artifact_driver_is_launched_directly_and_bound_around_the_run() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-function");
    let (temp, tool) = inc_fixture(|manifest| {
        manifest["files"]["prepare"] = json!("prepare.py");
        manifest["targets"]["target"]["prepare"]["command"] =
            json!(["python3", {"file": "prepare"}]);
        let target = &mut manifest["targets"]["target"]["driver"];
        target["command"] = json!([{"artifact": "driver"}]);
        target["inputs"] = json!({"artifacts": ["driver"]});
    });
    let tool = tool.unwrap();
    let root = temp.path().canonicalize().unwrap();
    for file in ["driver.py", "codecs/default.py"] {
        fs::copy(source.join(file), root.join(file)).unwrap();
    }
    // Every bound file enters the target revision; the operations run here need no body.
    fs::write(root.join("operation.py"), "").unwrap();
    fs::write(
        root.join("prepare.py"),
        "import sys; sys.stdin.read()\n\
         print('{\"ok\":{\"artifacts\":{\"driver\":\"bin/driver\",\"subject\":\"subject.py\"},\
         \"target_artifact\":\"driver\"}}')\n",
    )
    .unwrap();
    let workspace = root.join("migrated");
    fs::create_dir_all(workspace.join("bin")).unwrap();
    fs::write(
        workspace.join("subject.py"),
        "def inc(n):\n    return n + 1\n",
    )
    .unwrap();
    // The prepared executable: a launcher for the Python driver, optionally editing itself.
    let artifact = workspace.join("bin/driver");
    let build = |edit: &str| {
        let driver = root.join("driver.py");
        let script = format!(
            "#!/bin/sh\n{edit}\nexec python3 {} \"$@\"\n",
            driver.display()
        );
        fs::write(&artifact, script).unwrap();
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let scenario = Scenario::from_body(json!({
        "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}],
        "points": {"after-call": {"after_step": 0, "components": ["result"]}},
    }))
    .unwrap();
    let mut target = tool.target(ToolSession {
        root: root.clone(),
        workspace,
        target: "target".into(),
    });
    let mut run = || {
        let revision = target.prepare("inc".into()).map_err(|err| err.message)?;
        target
            .run("inc".into(), revision, vec![scenario.clone()])
            .map_err(|err| err.message)
    };

    build("");
    let reply = run().unwrap();
    assert_eq!(
        reply.observations[0].observation.to_json(),
        json!({"result": {"ok": 2}})
    );

    // The artifact is bound as `prepared.driver`: a change during collection fails the run.
    build("echo '# edited' >> \"$0\"");
    assert_eq!(run().unwrap_err(), "target revision changed after prepare");
}
