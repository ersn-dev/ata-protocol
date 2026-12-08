use std::sync::Mutex;

use ata_types::{
    api::{ProposeRequest, RecordRequest, UnitRequest},
    compare::Status,
    json::{canonical_json, parse_strict, serde_json::json},
    protocol::TargetRole as _,
    scenario::Outcome,
};

use super::*;

const TOOL: &str = "textkit-pyo3";
const ORIGINAL_FILES: [&str; 3] = ["__init__.py", "stack.py", "words.py"];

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
        copy_files(&self.source_tool, &tool, &["discover.py", "prepare.py"]);
        let driver = "drivers/python-function";
        let driver_source = self.source_tool.join("../..").join(driver);
        let driver_target = self._temp.path().join(driver);
        copy_files(&driver_source, &driver_target, &["driver.py"]);
        copy_files(
            &driver_source.join("codecs"),
            &driver_target.join("codecs"),
            &["default.py", "rust_anything.py"],
        );
        let mut manifest =
            parse_strict(&fs::read_to_string(self.source_tool.join(MANIFEST_FILE)).unwrap())
                .unwrap();
        let pool = fs::read_to_string(self.source_tool.join("pools/textkit.jsonl")).unwrap();
        let small = pool
            .split_terminator('\n')
            .enumerate()
            .filter(|(i, _)| matches!(i + 1, 1 | 494 | 496))
            .map(|(_, row)| row)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(tool.join("small.jsonl"), small).unwrap();
        manifest["files"]["textkit-pool"] = json!("small.jsonl");
        manifest["files"]["textkit-heldout-pool"] = json!("small.jsonl");
        if python_port {
            // Exercise the actual tool's discovery and real driver with the standard
            // value codec, not an imitation of the native port or an engine fallback.
            copy_files(
                &self.original,
                &self.out.join("python/textkit"),
                &ORIGINAL_FILES,
            );
            fs::write(
                tool.join("prepare-python.py"),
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
            manifest["operations"]["prepare"]["command"][1] = json!("prepare-python.py");
            manifest["files"]["prepare"] = json!("prepare-python.py");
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
        .0
    }

    fn run(&self) -> String {
        let mut kernel = self.bind("rust-pyo3");
        let units = kernel.discover().unwrap().units;
        assert_eq!(units, ["textkit", "textkit-heldout"]);
        kernel.record(RecordRequest { units: None }).unwrap();
        let baseline = kernel.baseline(unit("textkit")).unwrap();
        assert_eq!(baseline.observations.len(), 3);
        assert!(
            matches!(&baseline.observations[0].observation.result, Some(Outcome::Ok(value)) if value.to_json() == "ae\u{301}b")
        );
        assert!(
            matches!(&baseline.observations[1].observation.result, Some(Outcome::Error(info)) if info.kind == "x-python-56616c75654572726f72")
        );
        let verify = kernel.verify(unit("textkit")).unwrap();
        assert_eq!(
            verify
                .report
                .points
                .iter()
                .map(|point| point.verdict())
                .collect::<Vec<_>>(),
            [Status::Match; 3]
        );
        for id in ["textkit", "textkit-heldout"] {
            let event = kernel.gate(unit(id)).unwrap().event;
            assert!(event.passed, "{id}: {:?}", event.reasons);
            assert_eq!(event.counts["match"], 3);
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
fn textkit_tool_refuses_go_and_gates_python_port() {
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
}

#[test]
fn context_projects_latest_visible_findings_and_preserves_ata_fields() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let directory = fixture.tools.join(TOOL);
    let manifest_path = directory.join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["files"]["context"] = json!("context.py");
    manifest["operations"]["context"] = json!({"mode":"own", "command":["python3", "context.py"]});
    fs::write(manifest_path, canonical_json(&manifest).unwrap()).unwrap();
    fs::write(
        directory.join("context.py"),
        r#"
import json, sys
request = json.load(sys.stdin)
context = request['context']
assert all(item['source'] == 'ata' for item in context['items'])
assert context['data'] == {'ata': context['data']['ata']}
print(json.dumps({'ok': {
    'items': [{'severity': 'error', 'category': 'hint', 'message': 'tool advice'}],
    'text': ['context fixture'],
    'data': {'ata': {'workspace': 'tool-local'}, 'ata_count': len(context['items'])},
}}))
"#,
    )
    .unwrap();
    let (mut kernel, original) = bind_in(
        FsStore::with_key_dir(fixture.root.clone(), fixture.key.clone()),
        &fixture.root,
        &RoleBinding {
            plugin: TOOL.into(),
            role: "original".into(),
        },
        &RoleBinding {
            plugin: TOOL.into(),
            role: "rust-pyo3".into(),
        },
        &fixture.out,
        std::slice::from_ref(&fixture.tools),
        false,
    )
    .unwrap();
    let session = kernel
        .init(InitRequest {
            source: RoleBinding {
                plugin: TOOL.into(),
                role: "original".into(),
            },
            target: RoleBinding {
                plugin: TOOL.into(),
                role: "rust-pyo3".into(),
            },
            out: "out".into(),
        })
        .unwrap()
        .session;
    kernel.discover().unwrap();
    let mut runtime = Runtime {
        kernel,
        original,
        session,
        root: fixture.root.clone(),
        workspace: fixture.out.clone(),
    };
    let discovered = runtime.context(unit("textkit")).unwrap();
    assert_eq!(discovered["status"], "discovered");
    assert_eq!(discovered["phase"], "work");
    assert_eq!(discovered["data"]["ata"], json!({"workspace":"out"}));
    assert_eq!(
        runtime.context(unit("unknown")).unwrap_err().code,
        ErrorCode::UnknownUnit
    );

    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    assert!(runtime.api().gate(unit("textkit")).unwrap().event.passed);
    let verified = runtime.context(unit("textkit")).unwrap();
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["data"]["ata"]["last_gate"], true);
    assert_eq!(
        verified["text"],
        json!([{"source":"tool:textkit-pyo3", "body":"context fixture"}])
    );

    let words = fixture.out.join("python/textkit/words.py");
    let original = fs::read_to_string(&words).unwrap();
    fs::write(
        &words,
        format!("{original}\ndef slugify(*args, **kwargs):\n    return 'context-port-edit'\n"),
    )
    .unwrap();
    runtime
        .api()
        .propose(ProposeRequest {
            unit: "textkit".into(),
            contract: json!({
                "schema":"urn:ata-protocol:schema:contract:0", "scope":"textkit",
                "version":1, "compare":{"key_order":true, "messages":true}, "rules":{},
            })
            .to_string(),
            reason: "exercise pending review".into(),
        })
        .unwrap();
    let changed = runtime.context(unit("textkit")).unwrap();
    let canonical = canonical_json(&changed).unwrap();
    assert_eq!(
        canonical_json(&runtime.context(unit("textkit")).unwrap()).unwrap(),
        canonical
    );
    assert!(!canonical.contains(fixture.root.to_str().unwrap()));
    assert_eq!(changed["phase"], "review");
    assert_eq!(changed["status"], "recorded");
    assert_eq!(
        changed["data"]["ata"],
        json!({"workspace":"out", "last_gate":true})
    );
    let (tool, ata) = changed["items"].as_array().unwrap().split_last().unwrap();
    assert_eq!(tool["category"], "tool:textkit-pyo3/hint");
    assert_eq!(changed["data"]["tool:textkit-pyo3"]["ata_count"], ata.len());
    assert!(
        ata.iter().any(|item| {
            item["source"] == "ata"
                && item["category"] == "ata/mismatch"
                && item["location"]["path"] == "after-call:$.result.ok"
                && item["evidence"][0]["role"] == "baseline"
                && item["evidence"][1] == json!({"role":"port", "value":"\"context-port-edit\""})
        }),
        "{canonical}"
    );

    fs::remove_file(words).unwrap();
    let stale = runtime.context(unit("textkit")).unwrap();
    assert_eq!(stale["items"][0]["category"], "ata/stale");
    assert!(!canonical_json(&stale).unwrap().contains("words.py"));
}

#[cfg(target_os = "linux")]
#[test]
fn textkit_tool_binds_an_available_native_port() {
    const NATIVE_FILES: [&str; 2] = ["__init__.py", "_native.abi3.so"];
    let _serial = PROCESS_TEST.lock().unwrap();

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
            .points
            .iter()
            .all(|point| point.verdict() == Status::Match)
    );
}

#[test]
fn installed_tool_search_preserves_root_and_named_directory_order() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let earlier = fixture._temp.path().join("earlier");
    let named = earlier.join(TOOL);
    fs::create_dir_all(&named).unwrap();
    fs::write(named.join(MANIFEST_FILE), "{}").unwrap();
    let direct_tool = fixture.tools.join(TOOL);
    fs::copy(direct_tool.join(MANIFEST_FILE), earlier.join(MANIFEST_FILE)).unwrap();
    let binding = RoleBinding {
        plugin: TOOL.into(),
        role: "original".into(),
    };
    for roots in [
        vec![earlier, direct_tool.clone()],
        vec![named, direct_tool.clone()],
    ] {
        let Err(err) = load(&binding, &roots, true) else {
            panic!("a later tool overrode the first named manifest");
        };
        assert!(err.message.contains("missing"), "{}", err.message);
    }
    assert!(load(&binding, std::slice::from_ref(&direct_tool), true).is_ok());
    assert!(load(&binding, &[direct_tool], false).is_err());
}

fn native_filenames() -> Vec<String> {
    let result = std::process::Command::new("python3")
        .args(["-c", "from importlib.machinery import EXTENSION_SUFFIXES; print(*EXTENSION_SUFFIXES, sep='\\n')"])
        .output()
        .unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|suffix| format!("_native{suffix}"))
        .collect()
}

#[test]
fn textkit_prepare_binds_package_files_and_refuses_ambiguous_native() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let package = fixture.out.join("python/textkit_rs");
    fs::create_dir_all(package.join("helpers")).unwrap();
    fs::create_dir_all(package.join("__pycache__")).unwrap();
    let native = native_filenames();
    fs::write(package.join("__init__.py"), []).unwrap();
    fs::write(package.join(&native[0]), []).unwrap();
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
            "python/textkit_rs/__init__.py".into(),
            format!("python/textkit_rs/{}", native[0]),
            "python/textkit_rs/helpers/value.py".into(),
        ]
    );

    let tool = Tool::load(fixture.tools.join(TOOL).join(MANIFEST_FILE), TOOL.into()).unwrap();
    let mut target = tool.target(ToolSession {
        root: fixture.root.clone(),
        out: fixture.out.clone(),
        original: "original".into(),
        target: "rust-pyo3".into(),
    });
    let initial = target.prepare("textkit".into()).unwrap();
    fs::write(cache, b"updated cache").unwrap();
    assert_eq!(initial, target.revision("textkit".into()).unwrap());
    fs::write(&helper, b"value = 2\n").unwrap();
    assert_ne!(initial, target.revision("textkit".into()).unwrap());
    let err = target
        .run("textkit".into(), initial, Vec::new())
        .unwrap_err();
    assert_eq!(err.message, "target revision changed after prepare");

    let pool = fixture.tools.join(TOOL).join("small.jsonl");
    let moved_pool = pool.with_extension("bak");
    fs::rename(&pool, &moved_pool).unwrap();
    let err = target.revision("textkit".into()).unwrap_err();
    assert!(
        err.message.contains("small.jsonl") && err.message.contains("missing"),
        "{}",
        err.message
    );
    fs::rename(moved_pool, pool).unwrap();

    #[cfg(unix)]
    {
        let within = fixture.out.join("value.py");
        fs::rename(&helper, &within).unwrap();
        let current = target.revision("textkit".into()).unwrap();
        std::os::unix::fs::symlink(&within, &helper).unwrap();
        assert_ne!(target.revision("textkit".into()).unwrap(), current);

        let external = fixture.root.join("external.py");
        fs::rename(within, &external).unwrap();
        fs::remove_file(&helper).unwrap();
        std::os::unix::fs::symlink(external, &helper).unwrap();
        let err = target.revision("textkit".into()).unwrap_err();
        assert!(
            err.message
                .contains("escapes out: python/textkit_rs/helpers/value.py"),
            "{}",
            err.message
        );
        fs::remove_file(&helper).unwrap();
    }

    fs::write(package.join(&native[1]), []).unwrap();
    let err = kernel.scaffold(unit("textkit")).unwrap_err();
    assert_eq!(err.code, ErrorCode::RoleFailure);
    for expected in ["ambiguous-native", &native[0], &native[1]] {
        assert!(err.message.contains(expected), "{}", err.message);
    }
}
