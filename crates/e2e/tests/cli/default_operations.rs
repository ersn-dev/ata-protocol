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
            .env("ATA_MANIFEST_PATH", &self.tools)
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
        let started = self.json(&["start", "--manifest", tool, "--workspace", "migrated"], 0);
        fs::create_dir_all(self.workspace()).unwrap();
        started
    }
}

/// A tool written for one migration: a manifest, an encoded pool and the bundled test Python
/// function driver. Its build step "compiles" `draft.py` into the artifact the driver runs.
fn ad_hoc_tool(directory: &Path) {
    ata_testkit::install_python_driver(directory);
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
    fs::write(directory.join("ata-manifest.json"), manifest).unwrap();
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
fn manifest_checker_example_gates_with_default_operations_and_checker() {
    let example = repository().join("examples/manifest-checker");
    for script in ["discover.py", "prepare.py"] {
        assert!(!example.join(script).exists(), "{script}");
    }
    let project = tempfile::tempdir().unwrap();
    for dir in ["src", "data", "target", "tool/pools"] {
        fs::create_dir_all(project.path().join(dir)).unwrap();
    }
    fs::copy(
        example.join("ata-manifest.json"),
        project.path().join("tool/ata-manifest.json"),
    )
    .unwrap();
    fs::copy(
        example.join("checker.py"),
        project.path().join("tool/checker.py"),
    )
    .unwrap();
    fs::copy(
        example.join("pools/main.jsonl"),
        project.path().join("tool/pools/main.jsonl"),
    )
    .unwrap();
    fs::copy(
        example.join("project/src/old.py"),
        project.path().join("src/old.py"),
    )
    .unwrap();
    fs::copy(
        example.join("project/data/rates.txt"),
        project.path().join("data/rates.txt"),
    )
    .unwrap();
    let clean_target = fs::read_to_string(example.join("project/target/new.rs")).unwrap();
    fs::write(project.path().join("target/new.rs"), &clean_target).unwrap();

    let session = Session::new(project, repository().join("examples"));
    let started = session.json(
        &[
            "start",
            "--manifest",
            "tool/ata-manifest.json",
            "--workspace",
            "target",
        ],
        0,
    );
    assert_eq!(started["units"][0]["unit"], "rates", "{started}");
    assert_eq!(started["units"][0]["source"], "python", "{started}");
    assert_eq!(started["recording"]["recorded"][0]["unit"], "rates");

    let diff = session.json(&["diff"], 0);
    assert_eq!(diff["different"], 0, "{diff}");

    // The custom `no-unsafe` checker catches forbidden `unsafe` in the target source.
    let with_unsafe = clean_target.replacen(
        "let total = amount * rate;",
        "let total = unsafe { amount * rate };",
        1,
    );
    fs::write(session.project.path().join("target/new.rs"), with_unsafe).unwrap();
    let rejected = session.json(&["--final", "rates"], 1);
    assert_eq!(rejected["units"][0]["event"]["passed"], false, "{rejected}");
    assert_eq!(
        rejected["units"][0]["independence"]["checkers"][0]["kind"], "x-no-unsafe",
        "{rejected}"
    );
    assert_eq!(
        rejected["units"][0]["independence"]["checkers"][0]["failed"], 1,
        "{rejected}"
    );

    // Restoring the clean target passes both behavioral checks and the custom checker.
    fs::write(session.project.path().join("target/new.rs"), &clean_target).unwrap();
    let done = session.json(&["--final", "rates"], 0);
    assert_eq!(done["end_state"], "done", "{done}");
    assert_eq!(done["units"][0]["event"]["passed"], true, "{done}");
    assert_eq!(
        done["units"][0]["independence"]["checkers"][0]["kind"], "x-no-unsafe",
        "{done}"
    );
    assert_eq!(
        done["units"][0]["independence"]["checkers"][0]["passed"], 1,
        "{done}"
    );
}

#[test]
fn cli_quickstart_example_runs_zero_manifest_workflow() {
    let example = repository().join("examples/cli-quickstart");
    let project = tempfile::tempdir().unwrap();
    for dir in ["src", "port"] {
        fs::create_dir_all(project.path().join(dir)).unwrap();
    }
    fs::copy(
        example.join("src/old.py"),
        project.path().join("src/old.py"),
    )
    .unwrap();
    fs::copy(
        example.join("port/new.rs"),
        project.path().join("port/new.rs"),
    )
    .unwrap();
    fs::copy(
        example.join("inputs.jsonl"),
        project.path().join("inputs.jsonl"),
    )
    .unwrap();

    let session = Session::new(project, repository().join("examples"));
    let started = session.json(
        &[
            "start",
            "--old",
            "python3 src/old.py",
            "--new",
            "port/app",
            "--build",
            "rustc new.rs -o app",
            "--inputs",
            "inputs.jsonl",
        ],
        0,
    );
    assert_eq!(started["units"][0]["unit"], "main", "{started}");

    let diff = session.json(&["diff"], 0);
    assert_eq!(diff["different"], 0, "{diff}");

    let done = session.json(&["--final", "main"], 0);
    assert_eq!(done["end_state"], "done", "{done}");
    assert_eq!(done["units"][0]["event"]["passed"], true, "{done}");
}
