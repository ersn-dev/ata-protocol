//! A shipped driver that is killed, or crashes, leaves none of its programs running.
#![cfg(unix)]

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use ata_types::json::serde_json::{Value, json};

const SID: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn wait_until(mut is_so: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    while !is_so() {
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}

fn is_running(pid: &str) -> bool {
    let shown = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let state = String::from_utf8(shown.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

/// Kill `ata driver <name>` in the middle of a step whose program writes its PID to `pid` in
/// `root` and then does not end.
fn kill_in_step(name: &str, root: &Path, slots: &Value, step: &Value) {
    let mut driver = Command::new(ata_testkit::ata_bin())
        .args(["driver", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let requests = [
        (
            "initialize",
            json!({
                "protocols": ["ata-driver-sequence/0"],
                "side": "original",
                "root": root,
                "slots": slots,
                "bindings": {"files": {}, "lock_files": {}, "artifacts": {}},
            }),
        ),
        ("begin", json!({"scenario_id": SID, "step_count": 1})),
        (
            "step",
            json!({"scenario_id": SID, "index": 0, "step": step, "points": {}}),
        ),
    ];
    let mut stdin = driver.stdin.take().unwrap();
    for (id, (method, params)) in requests.iter().enumerate() {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{request}").unwrap();
    }
    let mut pid = String::new();
    let has_started = wait_until(|| {
        pid = fs::read_to_string(root.join("pid")).unwrap_or_default();
        pid.ends_with('\n')
    });
    assert!(has_started, "{name}: the program did not start");
    let pid = pid.trim();
    assert!(is_running(pid), "{name}: the program ended too early");
    driver.kill().unwrap();
    driver.wait().unwrap();
    let has_ended = wait_until(|| !is_running(pid));
    if !has_ended {
        let _ = Command::new("kill").args(["-9", pid]).status();
    }
    assert!(has_ended, "{name}: the program outlived its driver");
}

#[test]
fn a_service_ends_with_its_killed_driver() {
    let root = tempfile::tempdir().unwrap();
    // It never says its port, so the driver waits for it.
    fs::write(root.path().join("app.sh"), "echo $$ >pid\nexec sleep 60\n").unwrap();
    let step = json!({"action": "request", "input": {"$map": [["method", "GET"], ["path", "/"]]}});
    let slots = json!({"app": "app.sh", "launch": ["sh"], "timeout_seconds": 60});
    kill_in_step("http-sequence", root.path(), &slots, &step);
}

#[test]
fn a_command_ends_with_its_killed_driver() {
    let root = tempfile::tempdir().unwrap();
    let pid = root.path().join("pid");
    let slots = json!({
        "program": ["sh", "-c", "echo $$ >\"$0\"; exec sleep 60", pid],
        "timeout_seconds": 60,
    });
    let step = json!({"action": "run", "input": {"$map": [["args", []]]}});
    kill_in_step("command", root.path(), &slots, &step);
}
