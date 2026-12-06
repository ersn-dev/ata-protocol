use std::sync::Mutex;

use ata_types::{
    api::{RecordRequest, UnitRequest},
    compare::Status,
    json::{canonical_json, parse_strict, serde_json::json},
    trace::Outcome,
};

use super::*;

const TOOL: &str = "textkit-pyo3";
const ORIGINAL_FILES: [&str; 3] = ["__init__.py", "stack.py", "words.py"];
const NATIVE_FILES: [&str; 2] = ["__init__.py", "_native.abi3.so"];

// Concurrent forks briefly inherit other tests' close-on-exec repository locks.
pub(crate) static PROCESS_TEST: Mutex<()> = Mutex::new(());

struct Fixture {
    root: PathBuf,
    tools: PathBuf,
    out: PathBuf,
    key: PathBuf,
    original: PathBuf,
    source_tool: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let tools = temp.path().join("tools");
        let out = root.join("out");
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let original = checkout.join("drivers/python-function/tests/fixtures/textkit/src/textkit");
        let source_tool = checkout.join("tools").join(TOOL);
        copy_files(&original, &root.join("src/textkit"), &ORIGINAL_FILES);
        fs::create_dir_all(&out).unwrap();
        Self {
            root,
            tools,
            out,
            key: temp.path().join("keys"),
            original,
            source_tool,
            _temp: temp,
        }
    }

    fn install_tool(&self, python_port: bool) {
        let tool = self.tools.join(TOOL);
        fs::create_dir_all(&tool).unwrap();
        let mut manifest =
            parse_strict(&fs::read_to_string(self.source_tool.join(MANIFEST_FILE)).unwrap())
                .unwrap();
        let pool = fs::read_to_string(self.source_tool.join("pools/textkit.jsonl")).unwrap();
        let small = pool
            .lines()
            .enumerate()
            .filter(|(i, _)| matches!(i + 1, 1 | 494 | 496))
            .map(|(_, row)| row)
            .collect::<Vec<_>>()
            .join("\n");
        let small_pool = tool.join("small.jsonl");
        fs::write(&small_pool, small).unwrap();
        for path in manifest["files"].as_object_mut().unwrap().values_mut() {
            *path = json!(self.source_tool.join(path.as_str().unwrap()));
        }
        manifest["files"]["textkit-pool"] = json!(small_pool);
        manifest["files"]["textkit-heldout-pool"] = json!(small_pool);
        for operation in ["discover", "prepare"] {
            manifest["operations"][operation]["command"][1] =
                json!(self.source_tool.join(format!("{operation}.py")));
        }
        for side in ["original", "port"] {
            manifest["components"]["drivers"][side]["command"][1] =
                manifest["files"]["python-function"].clone();
        }
        if python_port {
            // Exercise the actual tool's discovery and real driver with the standard
            // value codec, not an imitation of the native port or an engine fallback.
            copy_files(
                &self.original,
                &self.out.join("python/textkit"),
                &ORIGINAL_FILES,
            );
            let prepare = tool.join("prepare-python.py");
            fs::write(
                &prepare,
                r#"
import json
import sys
request = json.load(sys.stdin)
print(json.dumps({'ok': {'artifacts': {
    'package': 'python/textkit/__init__.py',
    'stack': 'python/textkit/stack.py',
    'words': 'python/textkit/words.py',
}}}))
"#,
            )
            .unwrap();
            manifest["operations"]["prepare"]["command"][1] = json!(prepare);
            manifest["files"]["prepare"] = json!(prepare);
            let drivers = &mut manifest["components"]["drivers"];
            drivers["port"]["slots"]["module"] = json!("textkit.words");
            for side in ["original", "port"] {
                let driver = &mut drivers[side];
                driver["slots"]
                    .as_object_mut()
                    .unwrap()
                    .remove("value_codec");
                driver["files"] = json!(["python-function", "default-codec"]);
            }
            manifest["files"]
                .as_object_mut()
                .unwrap()
                .remove("rust-anything-codec");
        }
        fs::write(tool.join(MANIFEST_FILE), canonical_json(&manifest).unwrap()).unwrap();
    }

    fn bind(&self, target_role: &str) -> Kernel {
        let source = RoleBinding {
            plugin: TOOL.into(),
            role: "original".into(),
        };
        let target = RoleBinding {
            plugin: TOOL.into(),
            role: target_role.into(),
        };
        let mut kernel = self.open(&source, &target);
        kernel
            .init(InitRequest {
                source,
                target,
                out: "out".into(),
            })
            .unwrap();
        kernel
    }

    fn open(&self, source: &RoleBinding, target: &RoleBinding) -> Kernel {
        let store = FsStore::with_key_dir(self.root.clone(), self.key.clone());
        bind_in(
            store,
            &self.root,
            source,
            target,
            &self.out,
            std::slice::from_ref(&self.tools),
            false,
        )
        .unwrap()
    }

    fn run(&self) -> String {
        let mut kernel = self.bind("rust-pyo3");
        let idl = kernel.discover().unwrap().idl;
        assert_eq!(
            idl.units.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
            ["textkit", "textkit-heldout"]
        );
        kernel.record(RecordRequest { units: None }).unwrap();
        let baseline = kernel.baseline(unit("textkit")).unwrap();
        assert_eq!(baseline.cases.len(), 3);
        assert!(
            matches!(&baseline.cases[0].observation.result, Outcome::Ok(value) if value.to_json() == "ae\u{301}b")
        );
        assert!(
            matches!(&baseline.cases[1].observation.result, Outcome::Error(info) if info.kind == "x-python-56616c75654572726f72")
        );
        let verify = kernel.verify(unit("textkit")).unwrap();
        assert_eq!(
            verify
                .report
                .cases
                .iter()
                .map(|case| case.status)
                .collect::<Vec<_>>(),
            [Status::Match; 3]
        );
        for id in ["textkit", "textkit-heldout"] {
            let event = kernel.gate(unit(id)).unwrap().event;
            assert!(event.passed, "{id}: {:?}", event.reasons);
            assert_eq!(event.counts.matched, 3);
            assert_eq!(
                event.target_revision.as_deref(),
                Some(verify.target_revision.as_str())
            );
        }
        verify.target_revision
    }
}

fn unit(id: &str) -> UnitRequest {
    UnitRequest { unit: id.into() }
}

fn copy_files(source: &Path, out: &Path, files: &[&str]) {
    fs::create_dir_all(out).unwrap();
    for file in files {
        fs::copy(source.join(file), out.join(file)).unwrap();
    }
}

#[test]
fn textkit_tool_refuses_go_and_gates_python_and_native_ports() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let rejected = Fixture::new();
    rejected.install_tool(false);
    let err = rejected.bind("go").discover().unwrap_err();
    assert_eq!(err.code, ErrorCode::RoleFailure);
    assert!(
        err.message
            .contains("unsupported-target: textkit-pyo3 supports target rust-pyo3 only; got 'go'")
    );

    let python = Fixture::new();
    python.install_tool(true);
    python.run();

    let package = env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".cache/ata-r0/ra-src/demo/fixtures/r0-base/python/textkit_rs"));
    let Some(package) =
        package.filter(|path| NATIVE_FILES.iter().all(|name| path.join(name).is_file()))
    else {
        eprintln!("skipping native textkit port: r0-base files not present under ~/.cache/ata-r0");
        return;
    };
    let native = Fixture::new();
    native.install_tool(false);
    copy_files(
        &package,
        &native.out.join("python/textkit_rs"),
        &NATIVE_FILES,
    );
    let original_revision = native.run();
    // Modify only the copy; an ELF shared object tolerates trailing bytes.
    use std::io::Write as _;
    fs::OpenOptions::new()
        .append(true)
        .open(native.out.join("python/textkit_rs/_native.abi3.so"))
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let source = RoleBinding {
        plugin: TOOL.into(),
        role: "original".into(),
    };
    let target = RoleBinding {
        plugin: TOOL.into(),
        role: "rust-pyo3".into(),
    };
    let changed = native
        .open(&source, &target)
        .verify(unit("textkit"))
        .unwrap();
    assert_ne!(changed.target_revision, original_revision);
    assert!(
        changed
            .report
            .cases
            .iter()
            .all(|case| case.status == Status::Match)
    );
}

#[test]
fn installed_manifest_order_is_shared_by_tools_and_legacy_plugins() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let legacy = fixture._temp.path().join("legacy");
    let named = legacy.join(TOOL);
    fs::create_dir_all(&named).unwrap();
    let mut manifest =
        parse_strict(include_str!("../../fake-plugin/plugin/ata-plugin.json")).unwrap();
    manifest["name"] = json!(TOOL);
    manifest["command"] = json!(["./not-installed-legacy-command"]);
    let legacy_manifest = named.join(LEGACY_MANIFEST_FILE);
    fs::write(&legacy_manifest, manifest.to_string()).unwrap();
    let binding = RoleBinding {
        plugin: TOOL.into(),
        role: "original".into(),
    };
    for earlier in [legacy, named] {
        let Err(err) = load(&binding, &[earlier, fixture.tools.clone()], true) else {
            panic!("later tool overrode earlier legacy plugin");
        };
        assert!(
            err.message.contains("not-installed-legacy-command"),
            "{}",
            err.message
        );
    }

    let direct_tool = fixture.tools.join(TOOL);
    assert!(matches!(
        load(&binding, std::slice::from_ref(&direct_tool), true),
        Ok(Installed::Tool(_))
    ));
    assert!(load(&binding, &[direct_tool], false).is_err());
}

#[test]
fn textkit_prepare_binds_package_files_and_refuses_ambiguous_native() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let package = fixture.out.join("python/textkit_rs");
    fs::create_dir_all(package.join("helpers")).unwrap();
    fs::create_dir_all(package.join("__pycache__")).unwrap();
    for file in NATIVE_FILES {
        fs::write(package.join(file), []).unwrap();
    }
    let helper = package.join("helpers/value.py");
    fs::write(&helper, b"value = 1\n").unwrap();
    let cache = package.join("__pycache__/value.pyc");
    fs::write(&cache, b"cache").unwrap();

    let mut kernel = fixture.bind("rust-pyo3");
    kernel.discover().unwrap();
    let mut paths = kernel.scaffold(unit("textkit")).unwrap().files;
    paths.sort();
    assert_eq!(
        paths,
        [
            "python/textkit_rs/__init__.py",
            "python/textkit_rs/_native.abi3.so",
            "python/textkit_rs/helpers/value.py",
        ]
    );

    let tool = Tool::load(fixture.tools.join(TOOL).join(MANIFEST_FILE), TOOL.into()).unwrap();
    let mut target = tool.target(ToolSession {
        root: fixture.root.clone(),
        out: fixture.out.clone(),
        original: "original".into(),
        target: "rust-pyo3".into(),
    });
    let initial = target.revision("textkit".into()).unwrap();
    fs::write(cache, b"updated cache").unwrap();
    assert_eq!(initial, target.revision("textkit".into()).unwrap());
    fs::write(helper, b"value = 2\n").unwrap();
    assert_ne!(initial, target.revision("textkit".into()).unwrap());

    fs::write(package.join("_native.so"), []).unwrap();
    let err = kernel.scaffold(unit("textkit")).unwrap_err();
    assert_eq!(err.code, ErrorCode::RoleFailure);
    for expected in ["ambiguous-native", "_native.abi3.so", "_native.so"] {
        assert!(err.message.contains(expected), "{}", err.message);
    }
}
