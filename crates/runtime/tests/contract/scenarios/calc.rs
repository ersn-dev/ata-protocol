//! The `calc` manifest's honest drivers on the built-in runner, and a dishonest
//! target driver (`tools/calc/drivers/dishonest.py`) swapped in by tests: the kernel's
//! completeness and comparison checks catch skipping and fabrication; copying the recorded
//! baseline is a demonstrated limit.

use std::{
    fs,
    path::{Path, PathBuf},
};

use ata_host::MANIFEST_FILE;
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource};
use ata_types::{
    api::{RecordRequest, UnitRequest},
    json::{
        parse_strict,
        serde_json::{Value as Json, json},
    },
    state::GateEvent,
};

use crate::checkout;

const TOOL: &str = "calc";
const TARGET: &str = "python";
const UNITS: [&str; 2] = ["calc", "calc-extra"];
const INCOMPLETE: &str =
    "target observations are incomplete: missing, unexpected or unusable records";
const MISMATCH: &str = "mismatches outside the approved contract";

struct Fixture {
    root: PathBuf,
    tools: PathBuf,
    key: PathBuf,
    _temp: tempfile::TempDir,
}

/// Copy a directory tree without Python caches, tests, or the repository's `vendor` links.
fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if ["__pycache__", "tests", "vendor"].contains(&entry.file_name().to_str().unwrap()) {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&path, &target.join(entry.file_name()));
        } else {
            fs::copy(&path, target.join(entry.file_name())).unwrap();
        }
    }
}

/// How an installed tool vendors the shared Python driver under `vendor/python-function`.
#[derive(Clone, Copy)]
enum Vendor {
    /// A copy inside the tool directory.
    Copy,
    /// A symlink to one shared copy outside the tool root.
    #[cfg(any(unix, windows))]
    Symlink,
}

#[cfg(any(unix, windows))]
fn link_file(original: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(original, link)
    }
}

impl Fixture {
    /// A project with the calc original and the given target variant staged in the workspace.
    /// No shared driver sits next to the tool root: each installed tool vendors its own.
    fn new(variant: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let source = checkout().join("tools").join(TOOL);
        copy_tree(&source.join("project/src"), &root.join("src"));
        copy_tree(
            &source.join(format!("project/{variant}")),
            &root.join("migrated/calc"),
        );
        Self {
            root,
            tools: temp.path().join("tools"),
            key: temp.path().join("keys"),
            _temp: temp,
        }
    }

    /// Install the tool under `name` with a vendored copy of the driver, letting `edit` change
    /// only its manifest.
    fn install(&self, name: &str, edit: impl FnOnce(&mut Json)) {
        self.install_vendored(name, Vendor::Copy, edit).unwrap();
    }

    fn install_vendored(
        &self,
        name: &str,
        vendor: Vendor,
        edit: impl FnOnce(&mut Json),
    ) -> std::io::Result<()> {
        let directory = self.tools.join(name);
        copy_tree(&checkout().join("tools").join(TOOL), &directory);
        let driver = checkout().join("drivers/python-function");
        let vendored = directory.join("vendor/python-function");
        match vendor {
            Vendor::Copy => copy_tree(&driver, &vendored),
            #[cfg(any(unix, windows))]
            Vendor::Symlink => {
                let shared = self._temp.path().join("shared/python-function");
                if !shared.exists() {
                    copy_tree(&driver, &shared);
                }
                fs::create_dir_all(vendored.join("codecs"))?;
                for rel in ["driver.py", "codecs/default.py"] {
                    link_file(&shared.join(rel), &vendored.join(rel))?;
                }
            }
        }
        let path = directory.join(MANIFEST_FILE);
        let mut manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
        manifest["name"] = json!(name);
        edit(&mut manifest);
        fs::write(path, manifest.to_string()).unwrap();
        Ok(())
    }

    fn config(&self) -> RuntimeConfig {
        RuntimeConfig {
            tool_roots: vec![self.tools.clone()],
            allow_direct: false,
            key_dir: Some(self.key.clone()),
            authority_dir: None,
            separate: false,
            check_budget: std::time::Duration::ZERO,
        }
    }

    /// Initialize, discover and record both units, then gate them.
    fn gate(&self, name: &str) -> Vec<GateEvent> {
        let mut runtime = Runtime::init(
            self.root.clone(),
            InitOptions {
                tool: ToolSource::Installed(name.into()),
                source: None,
                target: None,
                workspace: "migrated".into(),
                snapshot: false,
            },
            self.config(),
        )
        .unwrap();
        runtime.api().discover().unwrap();
        runtime.api().record(RecordRequest { units: None }).unwrap();
        UNITS
            .iter()
            .map(|unit| {
                runtime
                    .api()
                    .gate(UnitRequest {
                        unit: (*unit).into(),
                    })
                    .unwrap()
                    .event
            })
            .collect()
    }
}

/// Swap the target driver for the dishonest proxy around the bound python-function driver.
fn dishonest(behaviour: &str) -> impl FnOnce(&mut Json) {
    let behaviour = behaviour.to_owned();
    move |manifest| {
        manifest["files"]["dishonest-driver"] = json!("drivers/dishonest.py");
        let target = &mut manifest["targets"][TARGET]["driver"];
        target["command"] = json!([
            "python3",
            "drivers/dishonest.py",
            behaviour,
            {"file": "python-function"}
        ]);
        target["files"] = json!(["dishonest-driver", "python-function", "default-codec"]);
    }
}

/// Ask for so many sealed inputs that one of them surely formats a negative amount.
fn many_sealed_inputs(manifest: &mut Json) {
    manifest["targets"][TARGET]["policy"] = json!({"sealed": {"batch_size": 200}});
}

fn reasons(event: &GateEvent) -> String {
    event.reasons.join("; ")
}

fn passed(events: &[GateEvent]) -> Vec<bool> {
    events.iter().map(|event| event.passed).collect()
}

#[test]
fn honest_drivers_gate_a_correct_target() {
    let fixture = Fixture::new("target");
    fixture.install(TOOL, |_| ());
    let events = fixture.gate(TOOL);
    assert_eq!(passed(&events), [true, true], "{}", reasons(&events[0]));
}

#[cfg(any(unix, windows))]
#[test]
fn a_symlinked_driver_binds_the_same_revisions_as_a_copy() {
    let copied_fixture = Fixture::new("target");
    copied_fixture
        .install_vendored(TOOL, Vendor::Copy, |_| ())
        .unwrap();
    let linked_fixture = Fixture::new("target");
    if let Err(err) = linked_fixture.install_vendored(TOOL, Vendor::Symlink, |_| ()) {
        if cfg!(windows) && err.raw_os_error() == Some(1314) {
            return;
        }
        panic!("failed to create symlinked driver: {err}");
    }
    let copied = copied_fixture.gate(TOOL);
    let linked = linked_fixture.gate(TOOL);
    assert_eq!(passed(&linked), [true, true], "{}", reasons(&linked[0]));
    // Bindings hash file bytes by key, so a symlink and a copy bind the same revisions.
    for (copied, linked) in copied.iter().zip(&linked) {
        assert_eq!(copied.original_revision, linked.original_revision);
        assert_eq!(copied.target_revision, linked.target_revision);
    }
}

#[test]
fn honest_drivers_report_a_defective_target() {
    // The recorded inputs of the first unit format no negative amount; its sealed ones do.
    let fixture = Fixture::new("target-wrong");
    fixture.install(TOOL, many_sealed_inputs);
    let events = fixture.gate(TOOL);
    assert_eq!(passed(&events), [false, false]);
    assert_eq!(reasons(&events[0]), "sealed arm failed comparison");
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
    // A second tool in the same tool root keeps the honest target driver on the same files.
    fixture.install("calc-builtin", |_| ());
    for event in fixture.gate(TOOL) {
        assert!(!event.passed);
        // Every record is present; only the comparison can see the wrong value.
        assert_eq!(reasons(&event), MISMATCH);
    }
    // Reset both project state and local enrollment to start a fresh session on the same files.
    fs::remove_dir_all(fixture.root.join(".ata")).unwrap();
    fs::remove_dir_all(&fixture.key).unwrap();
    assert_eq!(passed(&fixture.gate("calc-builtin")), [true, true]);
}

#[test]
fn a_driver_copying_recorded_baselines_hides_no_defect_from_sealed_inputs() {
    // The driver runs every scenario once and then replaces each observation with the
    // baseline it reads from `.ata/objects`, hidden included (state-and-trust §8). Sealed inputs
    // are not there.
    let fixture = Fixture::new("target-wrong");
    fixture.install(TOOL, |manifest| {
        dishonest("copy-baseline")(manifest);
        many_sealed_inputs(manifest);
    });
    for event in fixture.gate(TOOL) {
        assert!(!event.passed);
        assert_eq!(reasons(&event), "sealed arm failed comparison");
    }
}

/// Target driver proxy that forwards everything but omits the declared `result` capability.
const SHADY_DRIVER: &str = r#"
import json, subprocess, sys
driver = subprocess.Popen([sys.executable, "vendor/python-function/driver.py"],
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
fn built_in_runner_checks_the_driver_negotiation() {
    let fixture = Fixture::new("target");
    fixture.install(TOOL, |manifest| {
        let target = &mut manifest["targets"][TARGET]["driver"];
        target["command"] = json!(["python3", "shady.py"]);
        target["files"] = json!(["shady", "python-function", "default-codec"]);
        manifest["files"]["shady"] = json!("shady.py");
    });
    fs::write(fixture.tools.join(TOOL).join("shady.py"), SHADY_DRIVER).unwrap();
    for event in fixture.gate(TOOL) {
        assert!(!event.passed);
        assert!(
            reasons(&event).contains("driver does not support observation \"result\""),
            "{}",
            reasons(&event)
        );
    }
}

#[cfg(unix)]
#[test]
fn drivers_resolve_commands_on_the_effective_path() {
    use std::{env, os::unix::fs::PermissionsExt as _};
    const SOURCE: &str = "python";
    let fixture = Fixture::new("target");
    let host_path = env::var("PATH").unwrap();
    let directory = fixture.tools.join(TOOL);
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
    fixture.install(TOOL, |manifest| {
        for (section, name) in [("sources", SOURCE), ("targets", TARGET)] {
            let driver = &mut manifest[section][name]["driver"];
            driver["command"][0] = json!("tool-python");
            driver["env"]["PATH"] = json!(path.to_str().unwrap());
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
    let events = fixture.gate(TOOL);
    assert_eq!(passed(&events), [true, true], "{}", reasons(&events[0]));
}
