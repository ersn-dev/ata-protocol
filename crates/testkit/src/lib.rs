//! Shared test fixtures for front ends using the real tool engine and Python driver.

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

static AGENT_BIN: LazyLock<PathBuf> = LazyLock::new(build_agent);

/// Locate the fake agent executable, building it once per test process.
/// Panics if Cargo fails to build the fixture.
pub fn fake_agent_bin() -> PathBuf {
    AGENT_BIN.clone()
}

/// Install the draft tool and its input-only scenario pool. Returns its manifest directory.
/// Panics if the fixture could not be installed or a scenario is invalid.
pub fn install_test_tool(directory: PathBuf, inputs: &[i64], components: &[&str]) -> PathBuf {
    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../drivers/python-function");
    let mut manifest = parse_strict(include_str!("../fixtures/inc/ata-tool.json")).unwrap();
    manifest["files"]["driver"] = json!(driver.join("driver.py"));
    manifest["files"]["codec"] = json!(driver.join("codecs/default.py"));
    for side in ["original", "port"] {
        manifest["components"]["drivers"][side]["command"][1] = manifest["files"]["driver"].clone();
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
    fs::create_dir_all(&directory).unwrap();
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

/// Create a temporary repository containing the original Python program.
/// Panics if the fixture could not be written.
pub fn fake_repo(program: &str) -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("create fixture repository");
    fs::create_dir(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/subject.py"), program).unwrap();
    repo
}

fn build_agent() -> PathBuf {
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "-p",
            "ata-testkit",
            "--bin",
            "ata-fake-agent",
            "--message-format=json",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run Cargo to build the fake agent");
    assert!(
        output.status.success(),
        "failed to build fake agent:\n{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    // Cargo reports artifact paths for cached builds as well, including a custom target directory.
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| parse_strict(line).ok())
        .find_map(|message| {
            if message["reason"] == "compiler-artifact"
                && message["target"]["name"] == "ata-fake-agent"
            {
                message["executable"].as_str().map(PathBuf::from)
            } else {
                None
            }
        })
        .expect("Cargo reported the fake agent executable")
}
