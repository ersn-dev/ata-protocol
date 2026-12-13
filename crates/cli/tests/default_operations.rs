//! Tools without discover or prepare scripts: the default operations run as host commands of
//! the real `ata` binary, which launches itself (the `ata` beside the running host).

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use ata_testkit::{INC_PROGRAM, fake_project};
use ata_types::{
    json::{parse_strict, serde_json::Value},
    scenario::Scenario,
};
use tempfile::TempDir;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Session {
    project: TempDir,
    data: TempDir,
    tools: PathBuf,
}

impl Session {
    fn new(project: TempDir, tools: PathBuf) -> Self {
        Self {
            project,
            data: tempfile::tempdir().unwrap(),
            tools,
        }
    }

    fn ata(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ata"))
            .current_dir(self.project.path())
            .env("ATA_TOOL_PATH", &self.tools)
            .env("XDG_DATA_HOME", self.data.path())
            .arg("--json")
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str], exit: i32) -> Value {
        let output = self.ata(args);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // Tool and build diagnostics share stderr; the CLI's error is its last line.
        let text = if exit == 2 {
            std::str::from_utf8(&output.stderr)
                .unwrap()
                .lines()
                .last()
                .unwrap()
        } else {
            std::str::from_utf8(&output.stdout).unwrap()
        };
        parse_strict(text).unwrap()
    }

    fn workspace(&self) -> PathBuf {
        self.project.path().join("migrated")
    }

    fn start(&self, tool: &str, side: &str) -> Value {
        let original = format!("{tool}:original");
        let target = format!("{tool}:{side}");
        self.json(
            &[
                "init",
                "--original",
                &original,
                "--target",
                &target,
                "--workspace",
                "migrated",
            ],
            0,
        );
        let discovered = self.json(&["discover"], 0);
        self.json(&["record"], 0);
        fs::create_dir_all(self.workspace()).unwrap();
        discovered
    }
}

/// `ata scenarios encode` with `input` on stdin.
fn encode(input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ata"))
        .args(["scenarios", "encode"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// A tool written for one migration: a manifest, an encoded pool and the shipped Python
/// function driver. Its build step "compiles" `draft.py` into the artifact the driver runs.
fn ad_hoc_tool(directory: &Path) {
    let driver = repository().join("drivers/python-function");
    fs::create_dir_all(directory.join("codecs")).unwrap();
    for file in ["driver.py", "codecs/default.py"] {
        fs::copy(driver.join(file), directory.join(file)).unwrap();
    }
    let bodies: String = [1, 2, -1]
        .iter()
        .map(|n| {
            format!(
                r#"{{"steps":[{{"action":"call","input":{{"$map":[["fn","inc"],["args",[{{"$int":"{n}"}}]]]}}}}],"points":{{"after-call":{{"after_step":0,"components":["result"]}}}}}}"#
            ) + "\n"
        })
        .collect();
    let encoded = encode(&bodies);
    assert!(encoded.status.success(), "{encoded:?}");
    let pool = String::from_utf8(encoded.stdout).unwrap();
    for line in pool.lines() {
        Scenario::from_json(&parse_strict(line).unwrap()).unwrap();
    }
    assert_eq!(pool.lines().count(), 3);
    fs::write(directory.join("pool.jsonl"), pool).unwrap();

    let driver = |import_root: &str| {
        format!(
            r#"{{"name": "python-function", "version": "0.1.0", "execution": "batch",
                "command": ["python3", "driver.py"], "files": ["driver", "codec"],
                "slots": {{"module": "subject", "import_root": "{import_root}", "observations": ["result"]}},
                "x-env": {{"PYTHONDONTWRITEBYTECODE": "1"}}}}"#
        )
    };
    let manifest = format!(
        r#"{{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "ad-hoc",
  "version": "0.1.0",
  "operations": {{
    "discover": {{"mode": "default", "command": ["ata", "operation", "discover"]}},
    "prepare": {{"mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {{
        "build": ["python3", "-c", "import shutil; shutil.copyfile('draft.py', 'subject.py')"],
        "artifacts": {{"subject": "subject.py"}}
      }}}}
  }},
  "components": {{"drivers": {{"original": {}, "target": {}}}}},
  "files": {{"driver": "driver.py", "codec": "codecs/default.py", "pool": "pool.jsonl"}},
  "original_files": {{"subject": "src/subject.py"}},
  "scenario_pools": {{"inc": "pool"}}
}}"#,
        driver("src"),
        driver(".")
    );
    fs::write(directory.join("ata-tool.json"), manifest).unwrap();
}

#[test]
fn ad_hoc_tool_with_default_operations_and_a_build_step_gates() {
    let tools = tempfile::tempdir().unwrap();
    ad_hoc_tool(&tools.path().join("ad-hoc"));
    let session = Session::new(fake_project(INC_PROGRAM), tools.path().to_owned());
    let discovered = session.start("ad-hoc", "python");
    assert_eq!(discovered["units"], parse_strict(r#"["inc"]"#).unwrap());

    // Nothing to build from yet: the default prepare reports the failed build step.
    let refused = session.json(&["files", "inc"], 2);
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("build_failed"),
        "{refused}"
    );

    let workspace = session.workspace();
    fs::write(
        workspace.join("draft.py"),
        INC_PROGRAM.replace("n + 1", "n + 2"),
    )
    .unwrap();
    let files = session.json(&["files", "inc"], 0);
    assert_eq!(files["files"], parse_strict(r#"["subject.py"]"#).unwrap());
    assert_eq!(session.json(&["gate", "inc"], 1)["event"]["passed"], false);

    // The built artifact, not the draft, is what runs and what the gate binds.
    fs::write(workspace.join("draft.py"), INC_PROGRAM).unwrap();
    let gate = session.json(&["gate", "inc"], 0);
    assert_eq!(gate["event"]["passed"], true);
    assert_eq!(gate["event"]["counts"]["match"], 3);
}

#[test]
fn repository_tool_without_operation_scripts_gates() {
    let calendar = repository().join("tools/calendar");
    for script in ["discover.py", "prepare.py"] {
        assert!(!calendar.join(script).exists(), "{script}");
    }
    let project = tempfile::tempdir().unwrap();
    fs::create_dir_all(project.path().join("src")).unwrap();
    fs::copy(
        calendar.join("project/src/workdays.py"),
        project.path().join("src/workdays.py"),
    )
    .unwrap();
    let session = Session::new(project, repository().join("tools"));
    let discovered = session.start("calendar", "python");
    assert_eq!(
        discovered["units"],
        parse_strict(r#"["calendar"]"#).unwrap()
    );

    // An unstaged target module cannot be bound.
    let refused = session.json(&["files", "calendar"], 2);
    assert!(
        refused["message"].as_str().unwrap().contains("workdays.py"),
        "{refused}"
    );
    let target = session.workspace().join("python");
    fs::create_dir_all(&target).unwrap();
    fs::copy(
        calendar.join("project/target/workdays.py"),
        target.join("workdays.py"),
    )
    .unwrap();
    assert_eq!(
        session.json(&["files", "calendar"], 0)["files"],
        parse_strict(r#"["python/workdays.py"]"#).unwrap()
    );
    assert_eq!(
        session.json(&["gate", "calendar"], 0)["event"]["passed"],
        true
    );
}

#[test]
fn scenarios_encode_refuses_repeated_scenarios() {
    let body = r#"{"steps":[{"action":"call","input":1}],"points":{"p":{"after_step":0,"components":["result"]}}}"#;
    let output = encode(&format!(
        "{body}\n{}\n",
        body.replace(":1}", r#":{"$int":"1"}}"#)
    ));
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("line 2: repeats scenario"), "{stderr}");
}
