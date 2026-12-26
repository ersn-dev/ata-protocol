//! The staged directory of `--env local`, the copy scan and `init` with project files and folders
//! (tool protocol §2.1, verification §6).

use std::{fs, path::Path};

use ata_host::{MANIFEST_FILE, store::FsStore};
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource, open};
use ata_types::{
    api::{ApiError, GateEnvironment, RecordRequest, UnitRequest},
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    scenario::Scenario,
    state::{GateEvent, Store as _},
};

use crate::{checkout, copy_files};

/// `discover` and `prepare` of the tool.
const OPERATION: &str = r#"
import json, sys
request = json.load(sys.stdin)
if request["operation"] == "discover":
    print(json.dumps({"ok": {"units": ["inc"]}}))
else:
    print(json.dumps({"ok": {"artifacts": {"port": "."}}}))
"#;

const ORIGINAL: &str = "from pathlib import Path\n\ndef inc(n):\n    \
    return n + int((Path(__file__).parent.parent / 'data/rate.txt').read_text())\n";

const DRIVER_CHECK: &str = "def _bindings(bindings):\n";
/// Hand the optional project bindings to the program while `_bindings` validates them.
const KEEP_BOUND: &str = "    \
    import os\n    \
    others = set(bindings) - set(BINDING_MAPS)\n    \
    os.environ['BOUND'] = json.dumps({name: bindings[name] for name in others})\n";

/// Reads the shared files by every path there is, and looks around when it is staged.
const TARGET: &str = r#"
import json
import os
from pathlib import Path
from alias import DATA

PROJECT = Path(__file__).resolve().parent.parent

def inc(n):
    bound = json.loads(os.environ["BOUND"])
    assert set(bound) == {"shared_files", "ignored_names"}, bound
    assert Path(bound["shared_files"]["data"]).is_relative_to(PROJECT / "data"), bound
    if os.sep + "ata-stage-" in str(PROJECT):
        assert not (PROJECT / "src").exists()
        assert not (PROJECT / "notes.txt").exists()
        assert not (PROJECT / "data/cache").exists()
        assert not (PROJECT / "data/deep/.git").exists()
        assert (PROJECT / "data/empty").is_dir()
        assert not any(name.startswith("gone") for name in os.listdir(PROJECT / "migrated"))
    rates = {(PROJECT / DATA / name).read_text() for name in NAMES}
    assert len(rates) == 1, rates
    return int(rates.pop()) + n
"#;

struct Project {
    temp: tempfile::TempDir,
}

impl Project {
    fn new(names: &[&str], edit: impl FnOnce(&mut Json)) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = Self { temp };
        let driver = checkout().join("drivers/python-function");
        copy_files(
            &driver.join("codecs"),
            &project.path("tool/codecs"),
            &["default.py"],
        );
        let driver = fs::read_to_string(driver.join("driver.py")).unwrap();
        assert_eq!(driver.matches(DRIVER_CHECK).count(), 1);
        let driver = driver.replace(DRIVER_CHECK, &format!("{DRIVER_CHECK}{KEEP_BOUND}"));
        project.write("tool/driver.py", &driver);
        project.write("tool/operation.py", OPERATION);
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", "inc"], ["args", [1]]]}}],
            "points": {"end": {"after_step": 0, "components": ["result"]}},
        }));
        let pool = canonical_json(&scenario.unwrap().to_json()).unwrap();
        project.write("tool/pool.jsonl", &pool);
        project.write("src/subject.py", ORIGINAL);
        project.write("data/rate.txt", "3");
        project.write("data/deep/rate.txt", "3");
        project.write("data/cache", "left out");
        project.write("data/deep/.git/HEAD", "left out");
        fs::create_dir(project.path("data/empty")).unwrap();
        project.write("notes.txt", "unbound");
        project.write(
            "migrated/subject.py",
            &format!("NAMES = {names:?}\n{TARGET}"),
        );
        project.write("migrated/alias.py", "DATA = 'data'\n");

        let manifest = include_str!("../../../testkit/fixtures/inc/ata-tool.json");
        let mut manifest = parse_strict(manifest).unwrap();
        manifest["original_files"] = json!({"old": "src"});
        manifest["shared_files"] = json!({"data": "data"});
        manifest["ignored_names"] = json!(["cache"]);
        manifest["targets"]["target"]["driver"]["inputs"] =
            json!({"shared_files": ["data"], "artifacts": ["port"]});
        edit(&mut manifest);
        let text = canonical_json(&manifest).unwrap();
        project.write(&format!("tool/{MANIFEST_FILE}"), &text);
        project
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        self.temp.path().join("project").join(path)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn config(&self) -> RuntimeConfig {
        RuntimeConfig {
            key_dir: Some(self.temp.path().join("keys")),
            ..RuntimeConfig::default()
        }
    }

    /// The part of a gate's report on where it ran and what the copy scan found.
    fn independence(&self, event: &GateEvent) -> Json {
        let store = FsStore::with_key_dir(self.path(""), self.temp.path().join("keys"));
        let digest = event.report_digest.clone().unwrap();
        let report = store.lock().unwrap().object(digest).unwrap().unwrap();
        parse_strict(&report).unwrap()["independence"].take()
    }

    fn init(&self) -> Result<Runtime, ApiError> {
        let options = InitOptions {
            tool: ToolSource::Manifest(Path::new("tool").join(MANIFEST_FILE)),
            source: None,
            target: None,
            workspace: "migrated".into(),
            snapshot: true,
        };
        Runtime::init(self.path(""), options, self.config())
    }
}

/// Record, compare in the project and gate in a staged copy; both must see the same target.
fn gate(project: &Project) {
    let mut runtime = project.init().unwrap();
    let recorded = runtime.record(RecordRequest { units: None }).unwrap();
    assert_eq!(recorded.recorded.len(), 1);
    let request = UnitRequest { unit: "inc".into() };
    let compared = runtime.api().compare(request).unwrap();
    let event = runtime.gate("inc".into()).unwrap().event;
    assert!(event.passed, "{:?}", event.reasons);
    assert_eq!(event.target_revision, Some(compared.target_revision));
    let isolation = &project.independence(&event)["execution_isolation"];
    assert_eq!(isolation["original_absent_checked"], true);
}

#[test]
fn a_staged_target_gets_the_shared_files_and_the_revision_of_an_unstaged_one() {
    gate(&Project::new(&["rate.txt", "deep/rate.txt"], |_| ()));
}

#[test]
fn a_shared_path_inside_another_one_is_staged_once() {
    let project = Project::new(&["rate.txt", "deep/rate.txt"], |manifest| {
        manifest["shared_files"] =
            json!({"all": "data", "data": "data/deep", "one": "data/rate.txt"});
    });
    let mut read_only = fs::metadata(project.path("data/rate.txt"))
        .unwrap()
        .permissions();
    read_only.set_readonly(true);
    fs::set_permissions(project.path("data/rate.txt"), read_only).unwrap();
    gate(&project);
}

#[cfg(unix)]
#[test]
fn links_lead_to_the_same_places_in_the_staged_directory() {
    use std::os::unix::fs::symlink;

    let project = Project::new(&["rate.txt", "in", "absolute", "away/rate.txt"], |_| ());
    let outside = project.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("rate.txt"), "3").unwrap();
    for (link, text) in [
        ("data/in", Path::new("deep/rate.txt")),
        ("data/absolute", &outside.join("rate.txt")),
        ("data/away", &outside),
        ("data/missing", Path::new("nowhere")),
        // The workspace is an artifact folder here.
        ("migrated/lib", &outside),
        ("migrated/alias.py", Path::new("real.py")),
    ] {
        if link == "migrated/alias.py" {
            fs::rename(project.path(link), project.path("migrated/real.py")).unwrap();
        }
        symlink(text, project.path(link)).unwrap();
    }
    gate(&project);
}

#[cfg(unix)]
#[test]
fn an_absolute_link_into_the_project_in_an_artifact_folder_is_refused() {
    use std::os::unix::fs::symlink;

    let project = Project::new(&["rate.txt"], |_| ());
    let outside = project.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::rename(
        project.path("migrated/alias.py"),
        project.path("migrated/real.py"),
    )
    .unwrap();
    symlink("real.py", project.path("migrated/alias.py")).unwrap();
    symlink(&outside, project.path("migrated/lib")).unwrap();
    let abs_link = project.path("migrated/abs");
    let target = project.path("migrated/real.py").canonicalize().unwrap();
    symlink(&target, &abs_link).unwrap();

    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    let err = runtime
        .api()
        .compare(UnitRequest { unit: "inc".into() })
        .unwrap_err();
    assert!(err.message.contains("migrated/abs"), "{}", err.message);
    assert!(err.message.contains("absolute path"), "{}", err.message);
    let gate_err = runtime.gate("inc".into()).unwrap_err();
    assert!(
        gate_err.message.contains("migrated/abs"),
        "{}",
        gate_err.message
    );
    assert!(
        gate_err.message.contains("absolute path"),
        "{}",
        gate_err.message
    );

    // Removing the absolute link leaves the relative intra-workspace link and the absolute
    // outside link, which stage cleanly with an identical target revision.
    fs::remove_file(&abs_link).unwrap();
    let compared = runtime
        .api()
        .compare(UnitRequest { unit: "inc".into() })
        .unwrap();
    let event = runtime.gate("inc".into()).unwrap().event;
    assert!(event.passed, "{:?}", event.reasons);
    assert_eq!(event.target_revision, Some(compared.target_revision));
}

#[cfg(unix)]
#[test]
fn a_workspace_link_to_original_files_is_refused_by_local_gate() {
    use std::os::unix::fs::symlink;

    let project = Project::new(&["rate.txt"], |_| ());
    // Even when only one file is an artifact, a workspace link into original_files is refused.
    let operation = OPERATION.replace(r#""port": ".""#, r#""port": "alias.py""#);
    project.write("tool/operation.py", &operation);
    symlink("../src/subject.py", project.path("migrated/cheat")).unwrap();

    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    let err = runtime.gate("inc".into()).unwrap_err();
    assert!(err.message.contains("migrated/cheat"), "{}", err.message);
    assert!(err.message.contains("original files"), "{}", err.message);
}

#[cfg(unix)]
#[test]
fn a_relative_link_out_of_the_workspace_in_an_artifact_folder_is_refused_by_local_gate() {
    use std::os::unix::fs::symlink;

    let project = Project::new(&["rate.txt"], |_| ());
    symlink("../notes.txt", project.path("migrated/esc")).unwrap();

    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    let err = runtime.gate("inc".into()).unwrap_err();
    assert!(err.message.contains("migrated/esc"), "{}", err.message);
}

#[cfg(unix)]
#[test]
fn a_deeper_shared_path_through_a_link_stages_the_same_as_unstaged() {
    use std::os::unix::fs::symlink;

    let project = Project::new(&["rate.txt", "link/rate.txt"], |manifest| {
        manifest["shared_files"] = json!({"a": "data/link/rate.txt", "data": "data"});
    });
    symlink("deep", project.path("data/link")).unwrap();
    gate(&project);
}

#[cfg(unix)]
#[test]
fn a_relative_link_out_of_the_workspace_is_not_staged() {
    use std::os::unix::fs::symlink;

    let project = Project::new(&["rate.txt"], |_| ());
    // An artifact folder must not hold such a link, so only one file is an artifact.
    let operation = OPERATION.replace(r#""port": ".""#, r#""port": "alias.py""#);
    project.write("tool/operation.py", &operation);
    let outside = project.temp.path().join("outside");
    fs::write(outside, "").unwrap();
    for (link, text) in [
        ("migrated/gone", "../../outside"),
        ("migrated/gone-too", "../notes.txt"),
    ] {
        symlink(text, project.path(link)).unwrap();
    }
    gate(&project);
}

#[test]
fn overlapping_project_files_are_refused_at_init_and_leave_no_state() {
    for path in ["src/subject.py", "migrated", "migrated/subject.py"] {
        let project = Project::new(&[], |manifest| {
            manifest["shared_files"]["more"] = json!(path);
        });
        let err = project.init().err().expect("refused shared path");
        assert!(err.message.contains(path), "{}", err.message);
        assert!(!project.path(".ata").exists());
    }
    #[cfg(unix)]
    for place in ["src", "migrated"] {
        let project = Project::new(&[], |_| ());
        fs::remove_dir_all(project.path("data")).unwrap();
        std::os::unix::fs::symlink(place, project.path("data")).unwrap();
        let err = project.init().err().expect("refused link");
        assert_eq!(err.code, ata_types::api::ErrorCode::InvalidRequest);
        assert!(!project.path(".ata").exists());
    }
}

#[test]
fn a_new_snapshot_with_overlapping_project_files_is_refused() {
    let project = Project::new(&["rate.txt"], |_| ());
    project.init().unwrap();
    let path = format!("tool/{MANIFEST_FILE}");
    let mut manifest = parse_strict(&fs::read_to_string(project.path(&path)).unwrap()).unwrap();
    manifest["shared_files"]["more"] = json!("migrated/subject.py");
    project.write(&path, &canonical_json(&manifest).unwrap());
    let err = Runtime::replace_snapshot(project.path(""), project.config()).unwrap_err();
    assert!(
        err.message.contains("overlaps the target workspace"),
        "{}",
        err.message
    );
}

#[test]
fn a_separate_gate_needs_the_original_folder_to_be_gone() {
    let project = Project::new(&["rate.txt", "deep/rate.txt"], |_| ());
    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    assert!(
        runtime
            .reproduce("inc".into())
            .unwrap()
            .fingerprints_digest
            .is_some()
    );
    drop(runtime);
    let gate = || {
        let config = RuntimeConfig {
            separate: true,
            ..project.config()
        };
        let mut runtime = open(project.path(""), config).unwrap();
        runtime.gate_with_env("inc".into(), GateEnvironment::Separate)
    };
    let refused = match gate() {
        Ok(gate) => {
            assert!(!gate.event.passed);
            format!("{:?}", gate.event.reasons)
        }
        Err(err) => err.message,
    };
    assert!(refused.contains("src"), "{refused}");

    fs::remove_dir_all(project.path("src")).unwrap();
    let event = gate().unwrap().event;
    assert!(event.passed, "{:?}", event.reasons);
    let isolation = &project.independence(&event)["execution_isolation"];
    assert_eq!(isolation["original_absent_checked"], true);
}

#[test]
fn an_original_file_in_an_artifact_folder_is_found_where_the_workspace_scan_does_not_look() {
    let project = Project::new(&["rate.txt"], |_| ());
    let source: String = (0..40)
        .map(|i| format!("value_{i} = compute({i})\n"))
        .collect();
    project.write("src/pkg/values.py", &source);
    // A compiled file that still holds the text of the original.
    let compiled = format!("\0\u{1}{source}\0");
    project.write("migrated/node_modules/values.bin", &compiled);
    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    let event = runtime.gate("inc".into()).unwrap().event;
    assert!(!event.passed);
    let independence = project.independence(&event);
    let found = independence["copy_scan"]["matches"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["original_path"], "src/pkg/values.py");
    assert_eq!(found[0]["target_path"], "node_modules/values.bin");
}
