//! Tools without discover or prepare scripts: the default operations run as host commands of
//! the real `ata` binary, which launches itself (the `ata` beside the running host).

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use ata_testkit::{INC_PROGRAM, fake_project};
use ata_types::{
    json::{canonical_json, parse_strict, serde_json::Value},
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
        Command::new(ata_testkit::ata_bin())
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

    fn start(&self, tool: &str) -> Value {
        let started = self.json(&["start", "--tool", tool, "--workspace", "migrated"], 0);
        fs::create_dir_all(self.workspace()).unwrap();
        started
    }
}

/// A tool written for one migration: a manifest, an encoded pool and the example Python
/// function driver. Its build step "compiles" `draft.py` into the artifact the driver runs.
fn ad_hoc_tool(directory: &Path) {
    let driver = repository().join("drivers/python-function");
    fs::create_dir_all(directory.join("codecs")).unwrap();
    for file in ["driver.py", "codecs/default.py"] {
        fs::copy(driver.join(file), directory.join(file)).unwrap();
    }
    let pool: String = [1, 2, -1]
        .iter()
        .map(|n| {
            let body = format!(
                r#"{{"steps":[{{"action":"call","input":{{"$map":[["fn","inc"],["args",[{{"$int":"{n}"}}]]]}}}}],"points":{{"after-call":{{"after_step":0,"components":["result"]}}}}}}"#
            );
            let scenario = Scenario::from_body(parse_strict(&body).unwrap()).unwrap();
            canonical_json(&scenario.to_json()).unwrap() + "\n"
        })
        .collect();
    fs::write(directory.join("pool.jsonl"), pool).unwrap();

    let driver = |import_root: &str| {
        format!(
            r#"{{"name": "python-function", "version": "0.1.0", "execution": "batch",
                "command": ["python3", "driver.py"], "files": ["driver", "codec"],
                "slots": {{"module": "subject", "import_root": "{import_root}", "observations": ["result"]}},
                "env": {{"PYTHONDONTWRITEBYTECODE": "1"}}}}"#
        )
    };
    let manifest = format!(
        r#"{{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "ad-hoc",
  "version": "0.1.0",
  "operations": {{
    "discover": {{"mode": "default", "command": ["ata", "operation", "discover"]}}
  }},
  "sources": {{"python": {{"driver": {}}}}},
  "targets": {{"python": {{
    "prepare": {{"mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {{
        "build": ["python3", "-c", "import shutil; shutil.copyfile('draft.py', 'subject.py')"],
        "artifacts": {{"subject": "subject.py"}}
      }}}},
    "driver": {}
  }}}},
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
    let started = session.start("ad-hoc");
    assert_eq!(started["units"][0]["unit"], "inc");
    assert_eq!(started["units"][0]["source"], "python");
    assert_eq!(started["recording"]["recorded"][0]["unit"], "inc");

    // Nothing to build from yet: the default prepare reports the failed build step.
    let refused = session.json(&["--final", "inc"], 1);
    assert_eq!(refused["units"][0]["event"]["passed"], false, "{refused}");
    let checks = refused["units"][0]["independence"]["checks"].to_string();
    assert!(checks.contains("build_failed"), "{refused}");

    let workspace = session.workspace();
    fs::write(
        workspace.join("draft.py"),
        INC_PROGRAM.replace("n + 1", "n + 2"),
    )
    .unwrap();
    let failed = session.json(&["--final", "inc"], 1);
    assert_eq!(failed["units"][0]["event"]["passed"], false, "{failed}");

    // The built artifact, not the draft, is what runs and what the gate binds.
    fs::write(workspace.join("draft.py"), INC_PROGRAM).unwrap();
    let done = session.json(&["--final", "inc"], 0);
    let event = &done["units"][0]["event"];
    assert_eq!(event["passed"], true, "{done}");
    assert!(event["counts"]["match"].as_u64().unwrap_or(0) >= 3);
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
    let started = session.start("calendar");
    assert_eq!(started["units"][0]["unit"], "calendar");
    assert_eq!(started["units"][0]["source"], "python");
    assert_eq!(started["recording"]["recorded"][0]["unit"], "calendar");

    // An unstaged target module cannot be bound.
    let refused = session.json(&["--final", "calendar"], 1);
    assert_eq!(refused["units"][0]["event"]["passed"], false, "{refused}");
    let checks = refused["units"][0]["independence"]["checks"].to_string();
    assert!(checks.contains("workdays.py"), "{refused}");
    let target = session.workspace().join("python");
    fs::create_dir_all(&target).unwrap();
    fs::copy(
        calendar.join("project/target/workdays.py"),
        target.join("workdays.py"),
    )
    .unwrap();
    let done = session.json(&["--final", "calendar"], 0);
    assert_eq!(done["units"][0]["event"]["passed"], true, "{done}");
}
