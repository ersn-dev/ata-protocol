//! Shared test fixtures for front ends using the real host and Python driver.
//!
//! - `ata_bin` / `mcp_bin`: locate the CLI and MCP binaries.
//! - `install_test_tool`: install a small tool into a project.
//! - `fake_project`: build a temporary project with an original Python program.
//! - `run_in_terminal`: run a command as a person in a terminal does.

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
pub const INC_MANIFEST_JSON: &str = include_str!("../fixtures/inc/ata-manifest.json");

static ATA_BIN: LazyLock<PathBuf> = LazyLock::new(|| build_workspace_bin("ata-cli", "ata"));
static MCP_BIN: LazyLock<PathBuf> = LazyLock::new(|| build_workspace_bin("ata-mcp", "ata-mcp"));

/// Locate the `ata` executable, building it once per test process.
/// Panics if Cargo fails to build the binary.
pub fn ata_bin() -> PathBuf {
    ATA_BIN.clone()
}

/// Locate the `ata-mcp` executable, building it once per test process.
/// Panics if Cargo fails to build the binary.
pub fn mcp_bin() -> PathBuf {
    MCP_BIN.clone()
}

/// Directory holding the test-only Python function batch driver fixture.
pub fn python_driver_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/python-driver")
}

/// Copy the test-only Python function driver (`driver.py` and `codecs/default.py`) into `directory`.
/// Panics if the files cannot be copied.
pub fn install_python_driver(directory: &Path) {
    let driver = python_driver_dir();
    fs::create_dir_all(directory.join("codecs")).unwrap();
    for file in ["driver.py", "codecs/default.py"] {
        fs::copy(driver.join(file), directory.join(file)).unwrap();
    }
}

/// Install the draft tool and its input-only scenario pool. Returns its manifest directory.
/// Panics if the fixture could not be installed or a scenario is invalid.
pub fn install_test_tool(directory: PathBuf, inputs: &[i64], components: &[&str]) -> PathBuf {
    let manifest = parse_strict(INC_MANIFEST_JSON).unwrap();
    install_python_driver(&directory);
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
        directory.join("ata-manifest.json"),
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

/// Turn sealed inputs off in the manifest of an installed test tool, for tests whose programs or
/// numbers fit only the recorded inputs. Panics if the manifest cannot be read or written.
pub fn turn_sealed_inputs_off(tool: &Path) {
    let path = tool.join("ata-manifest.json");
    let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["targets"]["target"]["policy"] = json!({"sealed": {"batch_size": 0}});
    fs::write(path, canonical_json(&manifest).unwrap()).unwrap();
}

/// Create a temporary project containing the original Python program.
/// Panics if the fixture could not be written.
pub fn fake_project(program: &str) -> tempfile::TempDir {
    let project = tempfile::tempdir().expect("create fixture project");
    fs::create_dir(project.path().join("src")).unwrap();
    fs::write(project.path().join("src/subject.py"), program).unwrap();
    project
}

/// Run `command` with stdin, stdout and stderr on one terminal, with `typed` as what the person
/// types, line by line. The terminal shows everything on one screen, so the answer has it all in
/// `stdout`, what was typed included, with plain line ends.
/// Panics if Python cannot be started.
#[cfg(unix)]
pub fn run_in_terminal(command: &Command, typed: &str) -> std::process::Output {
    const SCRIPT: &str = r#"
import errno, os, pty, subprocess, sys
master, slave = pty.openpty()
proc = subprocess.Popen(sys.argv[2:], stdin=slave, stdout=slave, stderr=slave, close_fds=True)
os.close(slave)
os.write(master, sys.argv[1].encode())
chunks = []
while True:
    try:
        data = os.read(master, 4096)
    except OSError as err:
        if err.errno == errno.EIO:
            break
        raise
    if not data:
        break
    chunks.append(data)
os.close(master)
code = proc.wait()
sys.stdout.buffer.write(b"".join(chunks).replace(b"\r\n", b"\n"))
sys.stdout.flush()
sys.exit(code)
"#;
    let mut python = Command::new("python3");
    python.args(["-c", SCRIPT, typed]);
    python.arg(command.get_program()).args(command.get_args());
    if let Some(directory) = command.get_current_dir() {
        python.current_dir(directory);
    }
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => python.env(name, value),
            None => python.env_remove(name),
        };
    }
    python.output().expect("run a command in a terminal")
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
