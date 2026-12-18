//! Shared test fixtures for front ends using the real host and Python driver.
//!
//! - `ata_bin` / `fake_launcher_bin` / `mcp_bin`: locate the CLI, test launcher and MCP binaries.
//! - `install_test_tool`: install a small tool into a project.
//! - `fake_project`: build a temporary project wired to the fake launcher.
//! - `bin/ata-fake-launcher`, `bin/ata-inc-fixture`: helper binaries for the fixtures.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::{fmt::Write as _, fs};

use ata_types::{
    json::{canonical_json, parse_strict, serde_json::json},
    scenario::Scenario,
};

/// A small original program covering a successful return and a program exception.
pub const INC_PROGRAM: &str =
    "def inc(n):\n    if n < 0:\n        raise ValueError('negative input')\n    return n + 1\n";

/// Raw manifest JSON for the `inc` test fixture tool.
pub const INC_MANIFEST_JSON: &str = include_str!("../fixtures/inc/ata-tool.json");

static ATA_BIN: LazyLock<PathBuf> = LazyLock::new(|| build_workspace_bin("ata-cli", "ata"));
static AGENT_BIN: LazyLock<PathBuf> =
    LazyLock::new(|| build_workspace_bin("ata-testkit", "ata-fake-launcher"));
static MCP_BIN: LazyLock<PathBuf> = LazyLock::new(|| build_workspace_bin("ata-mcp", "ata-mcp"));

/// Locate the `ata` executable, building it once per test process.
/// Panics if Cargo fails to build the binary.
pub fn ata_bin() -> PathBuf {
    ATA_BIN.clone()
}

/// Locate the fake launcher executable, building it once per test process.
/// Panics if Cargo fails to build the fixture.
pub fn fake_launcher_bin() -> PathBuf {
    AGENT_BIN.clone()
}

/// Locate the `ata-mcp` executable, building it once per test process.
/// Panics if Cargo fails to build the binary.
pub fn mcp_bin() -> PathBuf {
    MCP_BIN.clone()
}

/// Install the draft tool and its input-only scenario pool. Returns its manifest directory.
/// Panics if the fixture could not be installed or a scenario is invalid.
pub fn install_test_tool(directory: PathBuf, inputs: &[i64], components: &[&str]) -> PathBuf {
    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/python-function");
    let manifest = parse_strict(INC_MANIFEST_JSON).unwrap();
    fs::create_dir_all(directory.join("codecs")).unwrap();
    for file in ["driver.py", "codecs/default.py"] {
        fs::copy(driver.join(file), directory.join(file)).unwrap();
    }
    let mut pool = String::new();
    for input in inputs {
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [input]]]}}],
            "points": {"after-call": {"after_step": 0, "components": components}},
        }))
        .unwrap();
        writeln!(pool, "{}", canonical_json(&scenario.to_json()).unwrap()).unwrap();
    }
    fs::write(
        directory.join("ata-tool.json"),
        canonical_json(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(
        directory.join("operation.py"),
        include_str!("../fixtures/inc/operation.py"),
    )
    .unwrap();
    fs::write(directory.join("pool.jsonl"), pool).unwrap();
    directory
}

/// Create a temporary project containing the original Python program.
/// Panics if the fixture could not be written.
pub fn fake_project(program: &str) -> tempfile::TempDir {
    let project = tempfile::tempdir().expect("create fixture project");
    fs::create_dir(project.path().join("src")).unwrap();
    fs::write(project.path().join("src/subject.py"), program).unwrap();
    project
}

fn build_workspace_bin(package: &str, bin: &str) -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "-p",
            package,
            "--bin",
            bin,
            "--message-format=json",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run Cargo to build workspace binary");
    assert!(
        output.status.success(),
        "failed to build {package}/{bin}:\n{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    // Cargo reports artifact paths for cached builds as well, including a custom target directory.
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| parse_strict(line).ok())
        .find_map(|message| {
            if message["reason"] == "compiler-artifact" && message["target"]["name"] == bin {
                message["executable"].as_str().map(PathBuf::from)
            } else {
                None
            }
        })
        .expect("Cargo reported the binary executable")
}
