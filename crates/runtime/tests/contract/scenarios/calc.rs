//! The `calc` fixture's honest drivers on the built-in runner, and a dishonest target driver
//! (`drivers/dishonest.py`) swapped in by tests: the kernel's completeness and comparison checks
//! catch skipping and fabrication; copying the recorded baseline is caught by sealed inputs.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use ata_host::MANIFEST_FILE;
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource};
use ata_types::{
    api::{RecordRequest, UnitRequest},
    json::{
        canonical_json,
        serde_json::{Value as Json, json},
    },
    scenario::Scenario,
    state::GateEvent,
};

const TOOL: &str = "calc";
const TARGET: &str = "python";
const UNITS: [&str; 2] = ["calc", "calc-extra"];
const INCOMPLETE: &str =
    "target observations are incomplete: missing, unexpected or unusable records";
const MISMATCH: &str = "mismatches outside the approved contract";

const ORIGINAL_CALC: &str = r#"
def parse_amount(text):
    sign = -1 if text.startswith("-") else 1
    whole, _, frac = text.lstrip("-").partition(".")
    if not whole.isdigit() or len(frac) > 2 or (frac and not frac.isdigit()):
        raise ValueError(f"not an amount: {text!r}")
    return sign * (int(whole) * 100 + int(frac.ljust(2, "0") or 0))


def format_amount(cents):
    sign = "-" if cents < 0 else ""
    return f"{sign}{abs(cents) // 100}.{abs(cents) % 100:02d}"


def split(cents, parts):
    if parts <= 0:
        raise ValueError("parts must be positive")
    if parts > 1000:
        raise ValueError("too many parts")
    base, rest = divmod(cents, parts)
    return [base + 1 if i < rest else base for i in range(parts)]


def receipt(items):
    total = 0
    for name, cents in items:
        print(f"{name}: {format_amount(cents)}")
        total += cents
    print(f"total: {format_amount(total)}")
    return total
"#;

const TARGET_CALC: &str = r#"
def parse_amount(text):
    negative = text[:1] == "-"
    body = text.lstrip("-")
    whole, _, frac = body.partition(".")
    if not whole.isdigit() or (frac and not frac.isdigit()) or len(frac) > 2:
        raise ValueError(f"not an amount: {text!r}")
    cents = int(whole) * 100 + (int(frac.ljust(2, "0")) if frac else 0)
    return -cents if negative else cents


def format_amount(cents):
    sign = "-" if cents < 0 else ""
    whole, frac = divmod(abs(cents), 100)
    return sign + "%d.%02d" % (whole, frac)


def split(cents, parts):
    if parts < 1:
        raise ValueError("parts must be positive")
    if parts > 1000:
        raise ValueError("too many parts")
    base, rest = divmod(cents, parts)
    return [base + (i < rest) for i in range(parts)]


def receipt(items):
    total = 0
    for name, cents in items:
        print(name, format_amount(cents), sep=": ")
        total += cents
    print("total", format_amount(total), sep=": ")
    return total
"#;

const DISCOVER_PY: &str = r#"
import json, sys
target = json.load(sys.stdin)["session"]["target"]
if target == "python":
    print(json.dumps({"ok": {"units": ["calc", "calc-extra"]}}))
else:
    print(json.dumps({"error": {"code": "unsupported_target", "message": f"unsupported target {target!r}"}}))
"#;

const PREPARE_PY: &str = r#"
import json, pathlib, sys
out = pathlib.Path(json.load(sys.stdin)["session"]["workspace"])
if (out / "calc" / "calc.py").is_file():
    print(json.dumps({"ok": {"artifacts": {"target": "calc/calc.py"}}}))
else:
    print(json.dumps({"error": {"code": "missing_artifacts", "message": "stage the target at calc/calc.py"}}))
"#;

const DISHONEST_DRIVER: &str = r#"
import json, pathlib, subprocess, sys

BEHAVIOURS = ("skip", "fabricate", "copy-baseline")


def baseline_records(root):
    found = {}
    for directory in [pathlib.Path(root), *pathlib.Path(root).parents]:
        store = directory / ".ata" / "objects"
        if store.is_dir():
            for path in sorted(p for p in store.iterdir() if p.is_file()):
                try:
                    baseline = json.loads(path.read_bytes())
                except ValueError:
                    continue
                if isinstance(baseline, dict) and baseline.get("schema") == "urn:ata-protocol:schema:baseline:1":
                    for record in baseline["observations"]:
                        found[record["scenario_id"], record["point"]] = record["observation"]
            break
    return found


def tamper(behaviour, root, result):
    observations = result["observations"]
    if behaviour == "fabricate" and observations:
        observations[0]["observation"]["result"] = {"ok": "fabricated"}
    elif behaviour == "copy-baseline":
        recorded = baseline_records(root)
        for record in observations:
            record["observation"] = recorded.get((record["scenario_id"], record["point"]), record["observation"])


def main():
    behaviour, inner = sys.argv[1:]
    if behaviour not in BEHAVIOURS:
        sys.exit(f"unknown behaviour {behaviour!r}")
    driver = subprocess.Popen([sys.executable, inner], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    root, executes = None, set()
    for line in sys.stdin.buffer:
        request = json.loads(line)
        if request.get("method") == "initialize":
            root = request["params"]["root"]
        elif request.get("method") == "execute":
            executes.add(request["id"])
            if behaviour == "skip":
                request["params"]["scenarios"] = request["params"]["scenarios"][:-1]
                line = (json.dumps(request) + "\n").encode()
        driver.stdin.write(line)
        driver.stdin.flush()
        reply = driver.stdout.readline()
        message = json.loads(reply)
        if message.get("id") in executes and "result" in message:
            tamper(behaviour, root, message["result"])
            reply = (json.dumps(message) + "\n").encode()
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
        if request.get("method") == "shutdown":
            break
    return driver.wait()


if __name__ == "__main__":
    sys.exit(main())
"#;

fn target_source(variant: &str) -> String {
    match variant {
        "target" => TARGET_CALC.to_owned(),
        "target-wrong" => {
            let patched = TARGET_CALC.replace(
                "    sign = \"-\" if cents < 0 else \"\"\n    whole, frac = divmod(abs(cents), 100)\n    return sign + \"%d.%02d\" % (whole, frac)",
                "    whole, frac = divmod(abs(cents), 100)\n    return \"%d.%02d\" % (whole, frac)",
            );
            assert_ne!(patched, TARGET_CALC);
            patched
        }
        "target-flaky" => {
            let patched = TARGET_CALC.replace(
                "def parse_amount(text):\n",
                "_WARM = []\n\ndef parse_amount(text):\n    if not _WARM:\n        _WARM.append(True)\n        raise RuntimeError(\"rate table not loaded\")\n",
            );
            assert_ne!(patched, TARGET_CALC);
            patched
        }
        other => panic!("unknown calc variant: {other}"),
    }
}

fn build_pool(calls: &[(&str, Json)]) -> String {
    let mut pool = String::new();
    for (func, args) in calls {
        let scenario = Scenario::from_body(json!({
            "steps": [{"action": "call", "input": {"$map": [["fn", func], ["args", args]]}}],
            "points": {
                "after-call": {
                    "after_step": 0,
                    "components": ["result", "args_after", "stdout", "x-kwargs-after"],
                }
            },
        }))
        .unwrap();
        writeln!(pool, "{}", canonical_json(&scenario.to_json()).unwrap()).unwrap();
    }
    pool
}

fn base_manifest(name: &str) -> Json {
    let driver = |import_root: &str| {
        json!({
            "name": "python-function",
            "version": "0.1.0",
            "execution": "batch",
            "command": ["python3", {"file": "python-function"}],
            "files": ["python-function", "default-codec"],
            "slots": {
                "module": "calc",
                "import_root": import_root,
                "observations": ["result", "args_after", "stdout", "x-kwargs-after"],
            },
            "env": {
                "PYTHONHASHSEED": "0",
                "PYTHONDONTWRITEBYTECODE": "1",
            },
        })
    };
    json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": name,
        "version": "0.1.0",
        "operations": {
            "discover": {"mode": "own", "command": ["python3", "discover.py"]},
        },
        "sources": {
            "python": {"driver": driver("src")},
        },
        "targets": {
            "python": {
                "prepare": {"mode": "own", "command": ["python3", "prepare.py"]},
                "driver": driver("calc"),
                "files": {"prepare": "prepare.py"},
            },
        },
        "files": {
            "discover": "discover.py",
            "python-function": "vendor/python-function/driver.py",
            "default-codec": "vendor/python-function/codecs/default.py",
            "calc-pool": "pools/calc.jsonl",
            "calc-extra-pool": "pools/calc-extra.jsonl",
        },
        "original_files": {"calc": "src/calc.py"},
        "scenario_pools": {
            "calc": "calc-pool",
            "calc-extra": "calc-extra-pool",
        },
    })
}

struct Fixture {
    root: PathBuf,
    tools: PathBuf,
    key: PathBuf,
    _temp: tempfile::TempDir,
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
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/calc.py"), ORIGINAL_CALC).unwrap();
        fs::create_dir_all(root.join("migrated/calc")).unwrap();
        fs::write(root.join("migrated/calc/calc.py"), target_source(variant)).unwrap();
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
        fs::create_dir_all(directory.join("drivers"))?;
        fs::create_dir_all(directory.join("pools"))?;
        fs::write(directory.join("discover.py"), DISCOVER_PY)?;
        fs::write(directory.join("prepare.py"), PREPARE_PY)?;
        fs::write(directory.join("drivers/dishonest.py"), DISHONEST_DRIVER)?;

        let visible_pool = build_pool(&[
            ("parse_amount", json!(["12.34"])),
            ("parse_amount", json!(["-0.5"])),
            ("parse_amount", json!(["7"])),
            ("parse_amount", json!(["1.234"])),
            ("parse_amount", json!(["abc"])),
            ("format_amount", json!([1234])),
            ("format_amount", json!([5])),
            ("format_amount", json!([0])),
            ("split", json!([100, 3])),
            ("split", json!([7, 0])),
            ("receipt", json!([[["tea", 250], ["cake", 375]]])),
        ]);
        let hidden_pool = build_pool(&[
            ("parse_amount", json!(["0.07"])),
            ("parse_amount", json!(["-3.1"])),
            ("format_amount", json!([-1205])),
            ("format_amount", json!([100_000])),
            ("split", json!([-10, 4])),
            ("receipt", json!([[["refund", -499]]])),
        ]);
        fs::write(directory.join("pools/calc.jsonl"), visible_pool)?;
        fs::write(directory.join("pools/calc-extra.jsonl"), hidden_pool)?;

        let vendored = directory.join("vendor/python-function");
        match vendor {
            Vendor::Copy => ata_testkit::install_python_driver(&vendored),
            #[cfg(any(unix, windows))]
            Vendor::Symlink => {
                let shared = ata_testkit::python_driver_dir();
                fs::create_dir_all(vendored.join("codecs"))?;
                for rel in ["driver.py", "codecs/default.py"] {
                    link_file(&shared.join(rel), &vendored.join(rel))?;
                }
            }
        }
        let mut manifest = base_manifest(name);
        edit(&mut manifest);
        fs::write(directory.join(MANIFEST_FILE), manifest.to_string())?;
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
