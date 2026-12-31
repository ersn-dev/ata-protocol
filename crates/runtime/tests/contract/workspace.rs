//! The staged directory of `--env local`, the copy scan and `init` with project files and folders
//! (tool protocol §2.1, verification §6).

use std::{fs, path::Path, time::Duration};

use ata_host::{MANIFEST_FILE, store::FsStore};
use ata_runtime::{
    AgentRuntime, InitOptions, Runtime, RuntimeConfig, ToolSource, open, open_agent,
};
use ata_types::{
    api::{
        ApiError, GateEnvironment, GateResponse, ProposeContractRequest, RecordRequest,
        SetModeRequest, UnitRequest,
    },
    decisions::{AcceptedBy, DecisionMode},
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    policy::VerificationMode,
    scenario::Scenario,
    state::{GateEvent, Store as _},
};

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
        ata_testkit::install_python_driver(&project.path("tool"));
        let driver = fs::read_to_string(project.path("tool/driver.py")).unwrap();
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

        let manifest = include_str!("../../../testkit/fixtures/inc/ata-manifest.json");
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

fn local_gate(runtime: &mut Runtime) -> Result<GateResponse, ApiError> {
    runtime.gate_with_options(
        "inc".into(),
        GateEnvironment::Local,
        VerificationMode::Default,
        false,
    )
}

/// Record, compare in the project and gate in a staged copy; both must see the same target.
fn gate(project: &Project) {
    let mut runtime = project.init().unwrap();
    let recorded = runtime.record(RecordRequest { units: None }).unwrap();
    assert_eq!(recorded.recorded.len(), 1);
    let request = UnitRequest { unit: "inc".into() };
    let compared = runtime.api().compare(request).unwrap();
    let event = local_gate(&mut runtime).unwrap().event;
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
    let gate_err = local_gate(&mut runtime).unwrap_err();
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
    let event = local_gate(&mut runtime).unwrap().event;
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
    let err = local_gate(&mut runtime).unwrap_err();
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
    let err = local_gate(&mut runtime).unwrap_err();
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
        runtime.gate_with_options(
            "inc".into(),
            GateEnvironment::Separate,
            VerificationMode::Default,
            false,
        )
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
    let event = local_gate(&mut runtime).unwrap().event;
    assert!(!event.passed);
    let independence = project.independence(&event);
    let found = independence["copy_scan"]["matches"].as_array().unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["original_path"], "src/pkg/values.py");
    assert_eq!(found[0]["target_path"], "node_modules/values.bin");
}

fn log_target_calls(project: &Project) -> std::path::PathBuf {
    let log = project.temp.path().join("target-calls.log");
    let path = project.path("migrated/subject.py");
    let source = fs::read_to_string(&path).unwrap();
    let log_literal = json!(log.to_str().unwrap());
    let patched = source.replace(
        "def inc(n):\n",
        &format!(
            "def inc(n):\n    with open({log_literal}, 'a', encoding='utf-8') as _log:\n        _log.write(f'{{n}}\\n')\n"
        ),
    );
    assert_ne!(source, patched);
    fs::write(path, patched).unwrap();
    log
}

fn call_count(log: &Path) -> usize {
    fs::read_to_string(log)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

fn fast_config(project: &Project) -> RuntimeConfig {
    RuntimeConfig {
        check_budget: Duration::ZERO,
        ..project.config()
    }
}

#[test]
fn cached_gate_reuses_result_without_restaging_or_incrementing_runs() {
    let project = Project::new(&["rate.txt"], |_| ());
    let log = log_target_calls(&project);
    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    drop(runtime);

    let mut runtime = open(project.path(""), fast_config(&project)).unwrap();
    let first = local_gate(&mut runtime).unwrap();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    assert!(!first.cached);
    assert!(!first.rerun_refused);
    assert!(!first.event.forced);
    assert_eq!(first.runs, 1);
    assert_eq!(first.forced_runs, 0);
    assert!(first.rerun_refused_at.is_empty());
    let first_calls = call_count(&log);
    assert!(first_calls > 0);

    let second = local_gate(&mut runtime).unwrap();
    assert!(second.event.passed, "{:?}", second.event.reasons);
    assert!(second.cached);
    assert!(!second.rerun_refused);
    assert_eq!(second.runs, 1);
    assert_eq!(second.forced_runs, 0);
    assert!(second.rerun_refused_at.is_empty());
    assert_eq!(call_count(&log), first_calls);
}

#[test]
fn user_again_forces_rerun() {
    let project = Project::new(&["rate.txt"], |_| ());
    let log = log_target_calls(&project);
    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    drop(runtime);

    let mut runtime = open(project.path(""), fast_config(&project)).unwrap();
    let first = local_gate(&mut runtime).unwrap();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    assert_eq!(first.runs, 1);
    assert_eq!(first.forced_runs, 0);
    let first_calls = call_count(&log);

    let second = runtime
        .gate_with_options(
            "inc".into(),
            GateEnvironment::Local,
            VerificationMode::Default,
            true,
        )
        .unwrap();
    assert!(second.event.passed, "{:?}", second.event.reasons);
    assert!(!second.cached);
    assert!(!second.rerun_refused);
    assert!(second.event.forced);
    assert_eq!(second.runs, 2);
    assert_eq!(second.forced_runs, 1);
    assert!(call_count(&log) > first_calls);
}

/// `ata --final inc --again` on the agent channel.
fn final_gate_again(agent: &mut AgentRuntime) -> GateResponse {
    let units = vec!["inc".into()];
    let report = agent.final_check(
        units,
        GateEnvironment::Local,
        VerificationMode::Default,
        true,
    );
    report.unwrap().units.remove(0).gate
}

#[test]
fn agent_again_under_ask_refuses_and_records_timestamp() {
    let project = Project::new(&["rate.txt"], |_| ());
    let log = log_target_calls(&project);
    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    drop(runtime);

    let config = fast_config(&project);
    let mut runtime = open(project.path(""), config.clone()).unwrap();
    let first = local_gate(&mut runtime).unwrap();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    let first_calls = call_count(&log);
    drop(runtime);

    let mut agent = open_agent(project.path(""), config.clone()).unwrap();
    let refused = final_gate_again(&mut agent);
    assert!(refused.event.passed, "{:?}", refused.event.reasons);
    assert!(refused.cached);
    assert!(refused.rerun_refused);
    assert_eq!(refused.runs, 1);
    assert_eq!(refused.forced_runs, 0);
    assert_eq!(refused.rerun_refused_at.len(), 1);
    assert_eq!(call_count(&log), first_calls);
    drop(agent);

    let mut runtime = open(project.path(""), config).unwrap();
    let cached = local_gate(&mut runtime).unwrap();
    assert!(cached.cached);
    assert_eq!(cached.runs, 1);
    assert_eq!(cached.forced_runs, 0);
    assert_eq!(cached.rerun_refused_at, refused.rerun_refused_at);
}

#[test]
fn agent_again_under_auto_forces_rerun() {
    let project = Project::new(&["rate.txt"], |_| ());
    let log = log_target_calls(&project);
    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    runtime
        .api()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    drop(runtime);

    let config = fast_config(&project);
    let mut runtime = open(project.path(""), config.clone()).unwrap();
    let first = local_gate(&mut runtime).unwrap();
    assert!(first.event.passed, "{:?}", first.event.reasons);
    let first_calls = call_count(&log);
    drop(runtime);

    let mut agent = open_agent(project.path(""), config.clone()).unwrap();
    let forced = final_gate_again(&mut agent);
    assert!(forced.event.passed, "{:?}", forced.event.reasons);
    assert!(!forced.cached);
    assert!(!forced.rerun_refused);
    assert_eq!(forced.runs, 2);
    assert_eq!(forced.forced_runs, 1);
    assert!(forced.rerun_refused_at.is_empty());
    assert!(call_count(&log) > first_calls);
}

#[test]
fn separate_gate_with_auto_contract_reuses_reproduce_and_counts_differences() {
    let project = Project::new(&["rate.txt"], |_| ());
    let subject_path = project.path("migrated/subject.py");
    let source = fs::read_to_string(&subject_path).unwrap();
    let patched = source.replace(
        "return int(rates.pop()) + n",
        "return int(rates.pop()) + n + (100 if n == 1 else 0)",
    );
    assert_ne!(source, patched);
    fs::write(&subject_path, patched).unwrap();

    let mut runtime = project.init().unwrap();
    runtime.record(RecordRequest { units: None }).unwrap();
    let scenario_id = runtime
        .api()
        .baseline(UnitRequest { unit: "inc".into() })
        .unwrap()
        .scenarios[0]
        .scenario_id
        .clone();
    assert!(
        runtime
            .reproduce("inc".into())
            .unwrap()
            .fingerprints_digest
            .is_some()
    );
    runtime
        .api()
        .set_mode(SetModeRequest {
            mode: DecisionMode::Auto,
        })
        .unwrap();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "inc",
        "revision": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "allow-one": {
                "category": "may-differ",
                "selector": {"scenario": scenario_id, "path": "end:$.result.ok"}
            }
        }
    })
    .to_string();
    let proposed = runtime
        .propose_contract(ProposeContractRequest {
            unit: "inc".into(),
            contract,
            reason: "accept intentional offset for n=1".into(),
        })
        .unwrap();
    assert_eq!(
        proposed.decision.as_ref().and_then(|d| d.mode),
        Some(DecisionMode::Auto)
    );
    drop(runtime);

    fs::remove_dir_all(project.path("src")).unwrap();
    let config = RuntimeConfig {
        separate: true,
        ..fast_config(&project)
    };
    let mut runtime = open(project.path(""), config).unwrap();
    let gate = runtime
        .gate_with_options(
            "inc".into(),
            GateEnvironment::Separate,
            VerificationMode::Default,
            false,
        )
        .unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert!(!gate.cached);
    assert_eq!(
        gate.decisions
            .differences
            .as_ref()
            .and_then(|m| m.get(&AcceptedBy::Auto))
            .copied(),
        Some(1),
        "{:?}",
        gate.decisions
    );
}

/// Passes the driver's requests on and writes each of them to stderr, as a logging driver does,
/// and to a file that shows that it did.
const LOGGING_DRIVER: &str = r#"
import os, subprocess, sys
log = open(os.environ["ATA_TEST_SEEN"], "ab", buffering=0)
driver = subprocess.Popen([sys.executable, "driver.py"], stdin=subprocess.PIPE)
for line in sys.stdin.buffer:
    log.write(line)
    sys.stderr.buffer.write(line)
    sys.stderr.flush()
    driver.stdin.write(line)
    driver.stdin.flush()
    if b'"shutdown"' in line:
        break
driver.stdin.close()
sys.exit(driver.wait())
"#;

/// A final check runs hidden and sealed inputs, and `ata reproduce` the hidden ones, also for a
/// person in a terminal. Only the stderr of a whole process can be read, so this test runs itself
/// once per channel.
#[test]
fn what_a_driver_writes_to_stderr_is_never_passed_on() {
    const CHANNEL: &str = "ATA_TEST_CHANNEL";
    let unit = || "inc".to_owned();
    if let Ok(channel) = std::env::var(CHANNEL) {
        let project = Project::new(&["rate.txt"], |manifest| {
            manifest["files"]["log"] = json!("log.py");
            for pointer in ["/targets/target/driver", "/sources/original/driver"] {
                let driver = manifest.pointer_mut(pointer).unwrap();
                driver["command"] = json!(["python3", "log.py"]);
                driver["files"] = json!(["driver", "codec", "log"]);
            }
        });
        project.write("tool/log.py", LOGGING_DRIVER);
        let mut runtime = project.init().unwrap();
        runtime.record(RecordRequest { units: None }).unwrap();
        drop(runtime);
        let (root, config) = (project.path(""), project.config());
        let (env, mode) = (GateEnvironment::Local, VerificationMode::Default);
        if channel == "agent" {
            let mut runtime = open_agent(root, config).unwrap();
            runtime.final_check(vec![unit()], env, mode, false).unwrap();
        } else {
            let mut runtime = open(root, config).unwrap();
            runtime.final_check(vec![unit()], env, mode, false).unwrap();
            runtime.reproduce(unit()).unwrap();
        }
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    for channel in ["agent", "person"] {
        let seen = folder.path().join(channel);
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workspace::what_a_driver_writes_to_stderr_is_never_passed_on",
                "--nocapture",
            ])
            .env(CHANNEL, channel)
            .env("ATA_TEST_SEEN", &seen)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{channel}: {stderr}");
        assert!(fs::read_to_string(&seen).unwrap().contains("\"scenarios\""));
        assert!(!stderr.contains("\"scenarios\""), "{channel}: {stderr}");
    }
}
