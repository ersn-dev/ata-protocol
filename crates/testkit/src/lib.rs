//! Shared fixtures for front ends exercising the real fake plugin over stdio.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::{env, fs};

use serde_json::{Value, json};

static PLUGIN_BIN: LazyLock<PathBuf> = LazyLock::new(build_binaries);

/// Build the workspace's fake binaries once per test process and locate the plugin executable.
/// Panics if Cargo fails to build the fixture.
pub fn fake_plugin_bin() -> PathBuf {
    PLUGIN_BIN.clone()
}

/// Locate the fake agent executable from the same build as the fake plugin.
/// Panics if Cargo fails to build the fixture or the executable is absent.
pub fn fake_agent_bin() -> PathBuf {
    let path =
        fake_plugin_bin().with_file_name(format!("ata-fake-agent{}", env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "fake agent was not built: {}",
        path.display()
    );
    path
}

/// Install the fake plugin manifest and return the directory to use as `ATA_PLUGIN_PATH`.
/// Panics if the fixture could not be installed.
pub fn install_fake_plugin(plugin_dir: impl AsRef<Path>) -> PathBuf {
    let plugin_dir = plugin_dir.as_ref();
    let mut manifest: Value =
        serde_json::from_str(include_str!("../../fake-plugin/plugin/ata-plugin.json"))
            .expect("valid fake plugin manifest");
    manifest["command"] = json!([fake_plugin_bin()]);
    fs::create_dir_all(plugin_dir).expect("create fake plugin directory");
    fs::write(plugin_dir.join("ata-plugin.json"), manifest.to_string())
        .expect("install fake plugin manifest");
    plugin_dir.to_owned()
}

/// Create a temporary repository containing the given `fake/units.json` fixture.
/// Panics if the fixture could not be written.
pub fn fake_repo(units_json: impl AsRef<[u8]>) -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("create fake repository");
    fs::create_dir(repo.path().join("fake")).expect("create fake source directory");
    fs::write(repo.path().join("fake/units.json"), units_json).expect("write fake units");
    repo
}

fn build_binaries() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new(env!("CARGO"))
        .args([
            "build",
            "-p",
            "ata-fake-plugin",
            "--bins",
            "--message-format=json",
        ])
        .current_dir(workspace)
        .output()
        .expect("run Cargo to build the fake plugin");
    assert!(
        output.status.success(),
        "failed to build fake binaries:\n{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    // Cargo reports the absolute artifact path for both fresh and cached builds. This also
    // honors CARGO_TARGET_DIR and any target configuration without reconstructing their paths.
    output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|message| {
            if message["reason"] == "compiler-artifact"
                && message["target"]["name"] == "ata-fake-plugin"
            {
                message["executable"].as_str().map(PathBuf::from)
            } else {
                None
            }
        })
        .expect("Cargo reported the fake plugin executable")
}
