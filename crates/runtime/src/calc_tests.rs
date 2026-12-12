//! An own planner and honest or dishonest runners selected from the
//! `calc` manifest, with the kernel's completeness and comparison checks unchanged.

use ata_types::{
    api::{RecordRequest, UnitRequest},
    json::serde_json::{Value as Json, json},
    state::GateEvent,
};

use super::*;

const TOOL: &str = "calc";
const UNITS: [&str; 2] = ["calc", "calc-hidden"];
const INCOMPLETE: &str =
    "target observations are incomplete: missing, unexpected or unusable records";
const MISMATCH: &str = "mismatches outside the approved contract";

struct Fixture {
    root: PathBuf,
    tools: PathBuf,
    key: PathBuf,
    _temp: tempfile::TempDir,
}

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "__pycache__" && entry.file_name() != "tests" {
                copy_tree(&path, &target.join(entry.file_name()));
            }
        } else {
            fs::copy(&path, target.join(entry.file_name())).unwrap();
        }
    }
}

impl Fixture {
    /// A project with the calc original, the given target variant staged in the workspace, and
    /// the tool installed next to a copy of the Python driver (as `../../drivers`).
    fn new(variant: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let source = checkout().join("tools").join(TOOL);
        copy_tree(&source.join("project/src"), &root.join("src"));
        copy_tree(
            &source.join(format!("project/{variant}")),
            &root.join("migrated/calc"),
        );
        copy_tree(
            &checkout().join("drivers/python-function"),
            &temp.path().join("drivers/python-function"),
        );
        Self {
            root,
            tools: temp.path().join("tools"),
            key: temp.path().join("keys"),
            _temp: temp,
        }
    }

    /// Install the tool under `name`, letting `edit` change only its manifest.
    fn install(&self, name: &str, edit: impl FnOnce(&mut Json)) {
        let directory = self.tools.join(name);
        copy_tree(&checkout().join("tools").join(TOOL), &directory);
        let path = directory.join(MANIFEST_FILE);
        let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
        manifest["name"] = json!(name);
        edit(&mut manifest);
        fs::write(path, manifest.to_string()).unwrap();
    }

    fn bindings(name: &str) -> (SideBinding, SideBinding) {
        let binding = |side: &str| SideBinding {
            tool: name.into(),
            side: side.into(),
        };
        (binding("original"), binding("python"))
    }

    fn store(&self) -> FsStore {
        FsStore::with_key_dir(self.root.clone(), self.key.clone())
    }

    /// Initialize, discover and record both units, then gate them.
    fn gate(&self, name: &str) -> Vec<GateEvent> {
        let (original, target) = Self::bindings(name);
        let workspace = self.root.join("migrated");
        let roots = std::slice::from_ref(&self.tools);
        let (mut kernel, _) = bind_in(
            self.store(),
            &self.root,
            &original,
            &target,
            &workspace,
            roots,
            false,
        )
        .unwrap();
        kernel
            .init(InitRequest {
                original,
                target,
                workspace: "migrated".into(),
            })
            .unwrap();
        kernel.discover().unwrap();
        kernel.record(RecordRequest { units: None }).unwrap();
        UNITS
            .iter()
            .map(|unit| {
                kernel
                    .gate(UnitRequest {
                        unit: (*unit).into(),
                    })
                    .unwrap()
                    .event
            })
            .collect()
    }
}

fn dishonest(behaviour: &str) -> impl FnOnce(&mut Json) {
    let behaviour = behaviour.to_owned();
    move |manifest| {
        manifest["components"]["x-runner"] = json!("dishonest");
        manifest["components"]["x-runners"]["dishonest"]["slots"]["behaviour"] = json!(behaviour);
    }
}

fn reasons(event: &GateEvent) -> String {
    event.reasons.join("; ")
}

fn passed(events: &[GateEvent]) -> Vec<bool> {
    events.iter().map(|event| event.passed).collect()
}

#[test]
fn honest_runner_and_own_planner_run_from_the_manifest() {
    let fixture = Fixture::new("target");
    fixture.install(TOOL, |_| ());
    let events = fixture.gate(TOOL);
    assert_eq!(passed(&events), [true, true], "{}", reasons(&events[0]));

    let roots = std::slice::from_ref(&fixture.tools);
    let plan = plan_in(fixture.store(), &fixture.root, "calc".into(), roots, false).unwrap();
    assert_eq!(plan["items"][0]["source"], "tool:calc");
    assert_eq!(plan["items"][0]["category"], "tool:calc/port-order");
    assert_eq!(
        plan["items"][0]["message"],
        "port parse_amount (5 scenarios)"
    );
    assert_eq!(
        plan["data"]["tool:calc"]["order"],
        json!(["parse_amount", "format_amount", "split", "receipt"])
    );

    // The same tool without its plan operation: planning is unavailable, not defaulted.
    let other = Fixture::new("target");
    other.install(TOOL, |manifest| {
        manifest["operations"]
            .as_object_mut()
            .unwrap()
            .remove("plan");
    });
    other.gate(TOOL);
    let roots = std::slice::from_ref(&other.tools);
    let err = plan_in(other.store(), &other.root, "calc".into(), roots, false).unwrap_err();
    assert!(
        err.message.contains("offers no plan operation"),
        "{}",
        err.message
    );
}

#[test]
fn honest_runner_reports_a_defective_target() {
    // Visible scenarios cover no negative format: only the hidden unit sees the defect.
    let fixture = Fixture::new("target-wrong");
    fixture.install(TOOL, |_| ());
    let events = fixture.gate(TOOL);
    assert_eq!(passed(&events), [true, false]);
    assert_eq!(reasons(&events[1]), MISMATCH);

    let flaky = Fixture::new("target-flaky");
    flaky.install(TOOL, |_| ());
    let events = flaky.gate(TOOL);
    assert_eq!(passed(&events), [false, false]);
}

#[test]
fn d1_skipped_scenario_fails_kernel_completeness() {
    let fixture = Fixture::new("target");
    fixture.install(TOOL, dishonest("skip"));
    for event in fixture.gate(TOOL) {
        assert!(!event.passed);
        assert!(reasons(&event).contains(INCOMPLETE), "{}", reasons(&event));
        assert!(event.counts.get("missing").is_some_and(|&count| count > 0));
    }
}

#[test]
fn d2_fabricated_value_fails_comparison_and_spares_other_tools() {
    let fixture = Fixture::new("target");
    fixture.install(TOOL, dishonest("fabricate"));
    // A second tool in the same tool root, without runner selection, uses the
    // built-in exchange on the same project files.
    fixture.install("calc-builtin", |manifest| {
        let components = manifest["components"].as_object_mut().unwrap();
        components.remove("x-runner");
        components.remove("x-runners");
    });
    for event in fixture.gate(TOOL) {
        assert!(!event.passed);
        // Attempts match the reply; only the comparison can see the wrong value.
        assert_eq!(reasons(&event), MISMATCH);
    }
    // Reset both project state and local enrollment to start a fresh session on the same files.
    fs::remove_dir_all(fixture.root.join(".ata")).unwrap();
    fs::remove_dir_all(&fixture.key).unwrap();
    assert_eq!(passed(&fixture.gate("calc-builtin")), [true, true]);
}

#[test]
fn d3_hidden_retry_is_caught_only_by_the_driver_attempt_log() {
    let fixture = Fixture::new("target-flaky");
    fixture.install(TOOL, dishonest("retry"));
    for event in fixture.gate(TOOL) {
        assert!(!event.passed);
        assert!(
            reasons(&event).contains("attempted 2 times but reported once"),
            "{}",
            reasons(&event)
        );
    }

    // Limit: without the driver-side count the retry is indistinguishable from honest
    // execution, and the defective target passes.
    let blind = Fixture::new("target-flaky");
    blind.install(TOOL, |manifest| {
        dishonest("retry")(manifest);
        let target = manifest["components"]["drivers"]["target"]
            .as_object_mut()
            .unwrap();
        target.remove("x-attempt-log");
    });
    assert_eq!(passed(&blind.gate(TOOL)), [true, true]);
}

#[test]
fn limit_runner_copying_recorded_baselines_passes_a_defective_target() {
    // The runner runs every scenario once (the attempt log agrees) and then replaces
    // each observation with the baseline it reads from `.ata/objects`, hidden included.
    let fixture = Fixture::new("target-wrong");
    fixture.install(TOOL, dishonest("copy-baseline"));
    assert_eq!(passed(&fixture.gate(TOOL)), [true, true]);
}

#[test]
fn runner_selection_needs_both_members_and_a_known_runner() {
    let fixture = Fixture::new("target");
    let path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    for (edit, message) in [
        (
            json!({"x-runner": null}),
            "components.x-runners and components.x-runner occur together",
        ),
        (
            json!({"x-runner": "missing"}),
            "selected runner \"missing\" is not in components.x-runners",
        ),
    ] {
        fixture.install(TOOL, |manifest| {
            let components = manifest["components"].as_object_mut().unwrap();
            match &edit["x-runner"] {
                Json::Null => drop(components.remove("x-runner")),
                selected => drop(components.insert("x-runner".into(), selected.clone())),
            }
        });
        let Err(err) = Tool::load(path.clone(), TOOL.into()) else {
            panic!("manifest accepted: {message}");
        };
        assert!(err.message.contains(message), "{}", err.message);
    }
}

#[test]
fn runner_receives_the_declared_driver_execution_shape() {
    let fixture = Fixture::new("target");
    // The calc runners speak only `batch`; they refuse a target driver declared as `sequence`,
    // which they can only see if the host forwards the declared shape.
    fixture.install(TOOL, |manifest| {
        manifest["components"]["drivers"]["target"]["execution"] = json!("sequence");
    });
    let events = fixture.gate(TOOL);
    assert_eq!(passed(&events), [false, false]);
    assert!(
        reasons(&events[0]).contains("unsupported driver execution 'sequence'"),
        "{}",
        reasons(&events[0])
    );
}

/// Target driver proxy that forwards everything but omits the declared `result` capability.
const SHADY_DRIVER: &str = r#"
import json, subprocess, sys
driver = subprocess.Popen([sys.executable, "../../drivers/python-function/driver.py"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE)
for line in sys.stdin.buffer:
    driver.stdin.write(line)
    driver.stdin.flush()
    reply = driver.stdout.readline()
    message = json.loads(reply)
    if message.get("id") == 1 and "result" in message:
        message["result"]["observations"].remove("result")
        reply = (json.dumps(message) + "\n").encode()
    sys.stdout.buffer.write(reply)
    sys.stdout.buffer.flush()
    if json.loads(line).get("method") == "shutdown":
        break
sys.exit(driver.wait())
"#;

#[test]
fn runner_selection_keeps_the_built_in_driver_negotiation_check() {
    for name in [TOOL, "calc-builtin"] {
        let fixture = Fixture::new("target");
        fixture.install(name, |manifest| {
            let target = &mut manifest["components"]["drivers"]["target"];
            target["command"] = json!(["python3", "shady.py"]);
            target["files"] = json!(["shady", "python-function", "default-codec"]);
            manifest["files"]["shady"] = json!("shady.py");
            if name != TOOL {
                let components = manifest["components"].as_object_mut().unwrap();
                components.remove("x-runner");
                components.remove("x-runners");
            }
        });
        fs::write(fixture.tools.join(name).join("shady.py"), SHADY_DRIVER).unwrap();
        for event in fixture.gate(name) {
            assert!(!event.passed, "{name}");
            assert!(
                reasons(&event).contains("driver does not support observation \"result\""),
                "{name}: {}",
                reasons(&event)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn runner_and_driver_resolve_commands_on_the_effective_path() {
    use std::os::unix::fs::PermissionsExt as _;
    for name in [TOOL, "calc-builtin"] {
        let fixture = Fixture::new("target");
        let host_path = env::var("PATH").unwrap();
        let directory = fixture.tools.join(name);
        let path = env::join_paths(
            [
                PathBuf::from("rel"),
                directory.join("decoy"),
                directory.join("bin"),
            ]
            .into_iter()
            .chain(env::split_paths(&host_path)),
        )
        .unwrap();
        fixture.install(name, |manifest| {
            for side in ["original", "target"] {
                let driver = &mut manifest["components"]["drivers"][side];
                driver["command"][0] = json!("tool-python");
                driver["x-env"]["PATH"] = json!(path.to_str().unwrap());
            }
            if name == TOOL {
                manifest["components"]["x-runners"]["honest"]["command"][0] = json!("tool-python");
            } else {
                let components = manifest["components"].as_object_mut().unwrap();
                components.remove("x-runner");
                components.remove("x-runners");
            }
        });
        for (dir, mode, script) in [
            ("rel", 0o755, "#!/bin/sh\nexit 99\n"),
            ("decoy", 0o644, "#!/bin/sh\nexit 98\n"),
            ("bin", 0o755, "#!/bin/sh\nexec python3 \"$@\"\n"),
        ] {
            fs::create_dir_all(directory.join(dir)).unwrap();
            let path = directory.join(dir).join("tool-python");
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        let events = fixture.gate(name);
        assert_eq!(
            passed(&events),
            [true, true],
            "{name}: {}",
            reasons(&events[0])
        );
    }
}
