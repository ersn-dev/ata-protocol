//! Integration tests for `ata-runtime` with the `textkit-pyo3` tool: binding native and Python
//! targets, initialization, and the agent channel.

mod checkers;
mod context_projection;
mod fixture;
mod tool_discovery;

use std::fs;

use ata_runtime::{InitOptions, Runtime, ToolSource};
use ata_types::{
    api::{ErrorCode, ProposeContractRequest, RecordRequest},
    json::serde_json::json,
    sides::TargetSide as _,
};

use crate::fixture::*;

#[test]
fn textkit_tool_refuses_go_and_gates_python_target() {
    let rejected = Fixture::new();
    rejected.install_tool(false);
    let Err(err) = rejected.init(Some("go")) else {
        panic!("an undeclared target bound");
    };
    assert_eq!(err.code, ErrorCode::SideFailure);
    assert!(
        err.message
            .contains("target \"go\" is not declared; declared targets: rust-pyo3"),
        "{}",
        err.message
    );

    let python = Fixture::new();
    python.install_tool(true);
    python.run();
}

#[cfg(target_os = "linux")]
#[test]
fn textkit_tool_binds_an_available_native_target() {
    use std::{env, path::PathBuf};

    use ata_types::compare::Status;

    const NATIVE_FILES: [&str; 2] = ["__init__.py", "_native.abi3.so"];

    // A locally built PyO3 `textkit_rs` package (rust-anything 47d5302's target implementation); CI has none.
    let package = env::var_os("ATA_TEXTKIT_NATIVE").map(PathBuf::from);
    let Some(package) =
        package.filter(|path| NATIVE_FILES.iter().all(|name| path.join(name).is_file()))
    else {
        eprintln!(
            "skipping native textkit target: set ATA_TEXTKIT_NATIVE to a built textkit_rs package"
        );
        return;
    };
    let native = Fixture::new();
    native.install_tool(false);
    copy_files(
        &package,
        &native.workspace.join("python/textkit_rs"),
        &NATIVE_FILES,
    );
    let original_revision = native.run();
    // Modify only the copy; an ELF shared object tolerates trailing bytes.
    use std::io::Write as _;
    fs::OpenOptions::new()
        .append(true)
        .open(native.workspace.join("python/textkit_rs/_native.abi3.so"))
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let changed = native.open().api().compare(unit("textkit")).unwrap();
    assert_ne!(changed.target_revision, original_revision);
    assert!(
        changed
            .comparison
            .points
            .iter()
            .all(|point| point.verdict() == Status::Match)
    );
}

fn native_filenames() -> Vec<String> {
    let result = std::process::Command::new("python3")
        .args(["-c", "from importlib.machinery import EXTENSION_SUFFIXES; print(*EXTENSION_SUFFIXES, sep='\\n')"])
        .output()
        .unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|suffix| format!("_native{suffix}"))
        .collect()
}

#[test]
fn textkit_prepare_binds_package_files_and_refuses_ambiguous_native() {
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let package = fixture.workspace.join("python/textkit_rs");
    fs::create_dir_all(package.join("helpers")).unwrap();
    fs::create_dir_all(package.join("__pycache__")).unwrap();
    let native = native_filenames();
    fs::write(package.join("__init__.py"), []).unwrap();
    fs::write(package.join(&native[0]), []).unwrap();
    let helper = package.join("helpers/value.py");
    fs::write(&helper, b"value = 1\n").unwrap();
    let cache = package.join("__pycache__/value.pyc");
    fs::write(&cache, b"cache").unwrap();

    let mut runtime = fixture.init(Some(TARGET)).unwrap();
    runtime.api().discover().unwrap();
    let mut paths = runtime.api().files(unit("textkit")).unwrap().files;
    paths.sort();
    assert_eq!(
        paths,
        [
            "python/textkit_rs/__init__.py".into(),
            format!("python/textkit_rs/{}", native[0]),
            "python/textkit_rs/helpers/value.py".into(),
        ]
    );

    let mut target = fixture.target();
    let initial = target.prepare("textkit".into()).unwrap();
    fs::write(cache, b"updated cache").unwrap();
    assert_eq!(initial, target.revision("textkit".into()).unwrap());
    fs::write(&helper, b"value = 2\n").unwrap();
    assert_ne!(initial, target.revision("textkit".into()).unwrap());
    let err = target
        .run("textkit".into(), initial, Vec::new())
        .unwrap_err();
    assert_eq!(err.message, "target revision changed after prepare");

    let pool = fixture.tools.join(TOOL).join("small.jsonl");
    let moved_pool = pool.with_extension("bak");
    fs::rename(&pool, &moved_pool).unwrap();
    let err = target.revision("textkit".into()).unwrap_err();
    assert!(
        err.message.contains("small.jsonl") && err.message.contains("missing"),
        "{}",
        err.message
    );
    fs::rename(moved_pool, pool).unwrap();

    #[cfg(unix)]
    {
        let within = fixture.workspace.join("value.py");
        fs::rename(&helper, &within).unwrap();
        let current = target.revision("textkit".into()).unwrap();
        std::os::unix::fs::symlink(&within, &helper).unwrap();
        assert_ne!(target.revision("textkit".into()).unwrap(), current);

        let external = fixture.root.join("external.py");
        fs::rename(within, &external).unwrap();
        fs::remove_file(&helper).unwrap();
        std::os::unix::fs::symlink(external, &helper).unwrap();
        let err = target.revision("textkit".into()).unwrap_err();
        assert!(
            err.message
                .contains("escapes the workspace: python/textkit_rs/helpers/value.py"),
            "{}",
            err.message
        );
        fs::remove_file(&helper).unwrap();
    }

    fs::write(package.join(&native[1]), []).unwrap();
    let err = runtime.api().files(unit("textkit")).unwrap_err();
    assert_eq!(err.code, ErrorCode::SideFailure);
    for expected in ["ambiguous_native", &native[0], &native[1]] {
        assert!(err.message.contains(expected), "{}", err.message);
    }
}

#[test]
fn failed_init_does_not_create_state_directory() {
    let fixture = Fixture::new();
    assert!(!fixture.root.join(".ata").exists());

    assert_eq!(
        Runtime::init(
            fixture.root.clone(),
            InitOptions {
                tool: ToolSource::Installed(TOOL.into()),
                source: None,
                target: None,
                workspace: ".ata/migrated".into(),
                snapshot: false,
            },
            fixture.config(),
        )
        .err()
        .unwrap()
        .code,
        ErrorCode::InvalidRequest
    );
    assert!(!fixture.root.join(".ata").exists());

    assert_eq!(
        Runtime::init(
            fixture.root.clone(),
            InitOptions {
                tool: ToolSource::Installed("missing-tool".into()),
                source: None,
                target: None,
                workspace: "migrated".into(),
                snapshot: false,
            },
            fixture.config(),
        )
        .err()
        .unwrap()
        .code,
        ErrorCode::SideFailure
    );
    assert!(!fixture.root.join(".ata").exists());
}

#[test]
fn runtime_into_api_binds_agent_channel_and_enforces_review_guards() {
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let mut runtime = fixture.runtime();
    runtime.api().record(RecordRequest { units: None }).unwrap();

    // Propose a contract so the unit enters review.
    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    let sid = baseline.scenarios[0].scenario_id.clone();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "allow": {
                "category": "may-differ",
                "selector": {"scenario": sid, "path": "after-call:$.result.ok"}
            }
        }
    });
    runtime
        .api()
        .propose_contract(ProposeContractRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "trigger review phase".into(),
        })
        .unwrap();

    // `into_api()` must hand the orchestrator an agent-restricted handle that enforces review guards.
    let mut api = runtime.into_api();
    assert_eq!(api.discover().unwrap_err().code, ErrorCode::ReviewRequired);
    assert_eq!(
        api.record(RecordRequest {
            units: Some(vec!["textkit".into()])
        })
        .unwrap_err()
        .code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        api.gate(unit("textkit")).unwrap_err().code,
        ErrorCode::ReviewRequired
    );
}
