use std::sync::Mutex;

use ata_types::{
    api::{
        AgentUnitState, DecideRequest, ProposalRequest, ProposeRequest, RecordRequest, UnitRequest,
        UnitStatus,
    },
    compare::{CompareReport, Diff, DiffKind, Outcome as CompareOutcome, PointReport, Status},
    contract::Category,
    json::{canonical_json, parse_strict, serde_json::json},
    protocol::TargetRole as _,
    scenario::{Outcome, Scenario},
    state::{SESSION_SCHEMA, Session},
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

    fn runtime(&self, target_role: &str) -> Runtime {
        let source = RoleBinding {
            plugin: TOOL.into(),
            role: "original".into(),
        };
        let target = RoleBinding {
            plugin: TOOL.into(),
            role: target_role.into(),
        };
        let (mut kernel, original) = bind_in(
            FsStore::with_key_dir(self.root.clone(), self.key.clone()),
            &self.root,
            &source,
            &target,
            &self.out,
            std::slice::from_ref(&self.tools),
            false,
        )
        .unwrap();
        let session = kernel
            .init(InitRequest {
                source,
                target,
                out: "out".into(),
            })
            .unwrap()
            .session;
        kernel.discover().unwrap();
        Runtime {
            kernel,
            original,
            session,
            root: self.root.clone(),
            workspace: self.out.clone(),
        }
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

#[test]
fn context_envelope_projects_may_differ_and_new_requirement_without_leaks() {
    let session = Session {
        schema: SESSION_SCHEMA.into(),
        repo_id: "0".repeat(32),
        source: RoleBinding {
            plugin: "p".into(),
            role: "original".into(),
        },
        target: RoleBinding {
            plugin: "p".into(),
            role: "port".into(),
        },
        out: "out".into(),
    };
    let state = AgentUnitState {
        unit: "calc".into(),
        status: UnitStatus::Recorded,
        review: false,
        last_gate: Some(false),
    };
    let report = CompareReport {
        arm_kind: "visible".into(),
        points: vec![
            PointReport {
                scenario_id: format!("sha256:{}", "1".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![
                    CompareOutcome {
                        category: Category::MayDiffer,
                        rule_id: Some("note".into()),
                        path: Some("after-call:$.result.ok{\"note\"}".into()),
                        status: Status::DiffersAsAllowed,
                        expectation: None,
                        differences: vec![Diff {
                            path: "after-call:$.result.ok{\"note\"}".into(),
                            kind: DiffKind::Value,
                            expected: Some("\"old\"".into()),
                            actual: Some("\"new\"".into()),
                        }],
                    },
                    CompareOutcome {
                        category: Category::Preserve,
                        rule_id: None,
                        path: None,
                        status: Status::Match,
                        expectation: None,
                        differences: Vec::new(),
                    },
                ],
                baseline_kind: None,
                baseline: None,
                port: None,
            },
            PointReport {
                scenario_id: format!("sha256:{}", "2".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::MayDiffer,
                    rule_id: Some("note".into()),
                    path: Some("after-call:$.result.ok{\"note\"}".into()),
                    status: Status::Match,
                    expectation: None,
                    differences: Vec::new(),
                }],
                baseline_kind: None,
                baseline: None,
                port: None,
            },
            PointReport {
                scenario_id: format!("sha256:{}", "3".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::NewRequirement,
                    rule_id: Some("req-ok".into()),
                    path: Some("after-call:$".into()),
                    status: Status::MeetsRequirement,
                    expectation: Some(json!({"result": {"ok": 42}})),
                    differences: Vec::new(),
                }],
                baseline_kind: None,
                baseline: None,
                port: None,
            },
            PointReport {
                scenario_id: format!("sha256:{}", "4".repeat(64)),
                point: "after-call".into(),
                outcomes: vec![CompareOutcome {
                    category: Category::NewRequirement,
                    rule_id: Some("req-fail".into()),
                    path: Some("after-call:$".into()),
                    status: Status::Mismatch,
                    expectation: Some(json!({"result": {"ok": 42}})),
                    differences: vec![Diff {
                        path: "after-call:$.result.ok".into(),
                        kind: DiffKind::Value,
                        expected: Some("42".into()),
                        actual: Some("0".into()),
                    }],
                }],
                baseline_kind: None,
                baseline: None,
                port: None,
            },
        ],
        unexpected: Vec::new(),
        failures: vec![("held-out-id".into(), "secret internal failure".into())],
        unapplied: Vec::new(),
        warnings: vec!["internal warning".into()],
    };
    let envelope = context::envelope(&session, state, Some(Ok(report))).unwrap();
    let canonical = canonical_json(&envelope).unwrap();
    assert!(!canonical.contains("held-out-id"));
    assert!(!canonical.contains("secret internal failure"));
    assert!(!canonical.contains("internal warning"));

    let items = envelope["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{canonical}");
    // Errors sort before info items; baseline-free new-requirement mismatch uses expectation role.
    assert_eq!(items[0]["id"], "ata:1");
    assert_eq!(items[0]["severity"], "error");
    assert_eq!(items[0]["category"], "ata/mismatch");
    assert_eq!(
        items[0]["contract"],
        json!({"category": "new-requirement", "result": "fails"})
    );
    assert_eq!(
        items[0]["evidence"],
        json!([{"role": "expectation", "value": "42"}, {"role": "port", "value": "0"}])
    );

    assert_eq!(items[1]["severity"], "info");
    assert_eq!(items[1]["category"], "ata/contract");
    assert_eq!(
        items[1]["contract"],
        json!({"category": "may-differ", "result": "differs-as-allowed"})
    );
    assert_eq!(
        items[1]["evidence"],
        json!([{"role": "baseline", "value": "\"old\""}, {"role": "port", "value": "\"new\""}])
    );

    assert_eq!(items[2]["severity"], "info");
    assert_eq!(items[2]["category"], "ata/contract");
    assert_eq!(
        items[2]["contract"],
        json!({"category": "may-differ", "result": "match"})
    );
    assert!(items[2].get("evidence").is_none());

    assert_eq!(items[3]["severity"], "info");
    assert_eq!(items[3]["category"], "ata/contract");
    assert_eq!(
        items[3]["contract"],
        json!({"category": "new-requirement", "result": "meets-requirement"})
    );
    assert_eq!(items[3]["location"]["path"], "after-call:$");
}

#[test]
fn context_projects_may_differ_and_baseline_free_new_requirement_end_to_end() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime("rust-pyo3");
    let record = runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let baseline_digest = record.recorded[0].baseline.clone();
    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    let slugify_id = baseline.scenarios[0].scenario_id.clone();
    let chunk_match_id = baseline.scenarios[2].scenario_id.clone();

    let new_req = Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", "slugify"], ["args", ["new-req"]]]}
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"]
            }
        }
    }))
    .unwrap();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:0",
        "scope": "textkit",
        "version": 1,
        "compare": {"key_order": true, "messages": true},
        "x-scenarios": [new_req.to_json()],
        "rules": {
            "may-diff-slugify": {
                "category": "may-differ",
                "selector": {"scenario": slugify_id, "path": "after-call:$.result.ok"}
            },
            "may-diff-chunk": {
                "category": "may-differ",
                "selector": {"scenario": chunk_match_id, "path": "after-call:$.result.ok"}
            },
            "new-req": {
                "category": "new-requirement",
                "selector": {"scenario": new_req.scenario_id, "path": "after-call:$"},
                "expected": {
                    "result": {"ok": "custom-req"},
                    "args_after": ["new-req"],
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []}
                }
            }
        }
    });
    let proposal = runtime
        .api()
        .propose(ProposeRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "exercise may-differ and baseline-free new-requirement".into(),
        })
        .unwrap()
        .proposal;
    let contract_digest = proposal.artifact().to_owned();
    let reviewed = runtime
        .api()
        .proposal(ProposalRequest {
            proposal: proposal.id.clone(),
        })
        .unwrap();
    runtime
        .api()
        .decide(DecideRequest {
            proposal: proposal.id,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap();

    let words = fixture.out.join("python/textkit/words.py");
    let original_words = fs::read_to_string(&words).unwrap();
    let port_with = |new_req_result: &str| {
        format!(
            "{original_words}\n_orig_slugify = slugify\ndef slugify(text, sep='-', *, max_length=None):\n    if text == 'a..b':\n        return 'allowed-diff'\n    if text == 'new-req':\n        return {new_req_result:?}\n    return _orig_slugify(text, sep, max_length=max_length)\n"
        )
    };
    fs::write(&words, port_with("wrong-req")).unwrap();

    let failing = runtime.context(unit("textkit")).unwrap();
    let failing_canonical = canonical_json(&failing).unwrap();
    assert!(!failing_canonical.contains(fixture.root.to_str().unwrap()));
    assert!(!failing_canonical.contains(&baseline_digest));
    assert!(!failing_canonical.contains(&contract_digest));
    let failing_items = failing["items"].as_array().unwrap();
    assert_eq!(failing_items.len(), 3, "{failing_canonical}");
    assert!(failing_items.iter().any(|item| {
        item["severity"] == "error"
            && item["category"] == "ata/mismatch"
            && item["contract"] == json!({"category": "new-requirement", "result": "fails"})
            && item["location"]["scenario"] == new_req.scenario_id
            && item["location"]["path"] == "after-call:$.result.ok"
            && item["evidence"]
                == json!([
                    {"role": "expectation", "value": "\"custom-req\""},
                    {"role": "port", "value": "\"wrong-req\""}
                ])
    }));
    assert!(failing_items.iter().any(|item| {
        item["severity"] == "info"
            && item["category"] == "ata/contract"
            && item["contract"] == json!({"category": "may-differ", "result": "differs-as-allowed"})
            && item["location"]["scenario"] == slugify_id
            && item["evidence"][0]["role"] == "baseline"
            && item["evidence"][1] == json!({"role": "port", "value": "\"allowed-diff\""})
    }));
    assert!(failing_items.iter().any(|item| {
        item["severity"] == "info"
            && item["category"] == "ata/contract"
            && item["contract"] == json!({"category": "may-differ", "result": "match"})
            && item["location"]["scenario"] == chunk_match_id
            && item.get("evidence").is_none()
    }));

    fs::write(&words, port_with("custom-req")).unwrap();
    let passing = runtime.context(unit("textkit")).unwrap();
    let passing_items = passing["items"].as_array().unwrap();
    assert_eq!(passing_items.len(), 3, "{passing}");
    assert!(passing_items.iter().any(|item| {
        item["severity"] == "info"
            && item["category"] == "ata/contract"
            && item["contract"]
                == json!({"category": "new-requirement", "result": "meets-requirement"})
            && item["location"]["scenario"] == new_req.scenario_id
            && item["location"]["path"] == "after-call:$"
    }));
    let gate = runtime.api().gate(unit("textkit")).unwrap().event;
    assert!(gate.passed, "{:?}", gate.reasons);
    assert_eq!(gate.counts["differs-as-allowed"], 1);
    assert_eq!(gate.counts["meets-requirement"], 1);
}

#[test]
fn zero_baseline_unit_verifies_and_gates_through_runtime_and_context() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(true);
    let mut runtime = fixture.runtime("rust-pyo3");
    // Do NOT call `record`: the unit stays at `Discovered` with zero baseline.
    let new_req = Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": [["fn", "slugify"], ["args", ["brand-new"]]]}
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"]
            }
        }
    }))
    .unwrap();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:0",
        "scope": "textkit",
        "version": 1,
        "compare": {"key_order": true, "messages": true},
        "x-scenarios": [new_req.to_json()],
        "rules": {
            "brand-new-req": {
                "category": "new-requirement",
                "selector": {"scenario": new_req.scenario_id, "path": "after-call:$"},
                "expected": {
                    "result": {"ok": "brand-new"},
                    "args_after": ["brand-new"],
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []}
                }
            }
        }
    });
    let proposal = runtime
        .api()
        .propose(ProposeRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "zero-baseline requirement".into(),
        })
        .unwrap()
        .proposal;
    let reviewed = runtime
        .api()
        .proposal(ProposalRequest {
            proposal: proposal.id.clone(),
        })
        .unwrap();
    runtime
        .api()
        .decide(DecideRequest {
            proposal: proposal.id,
            proposal_digest: reviewed.proposal_digest,
            approve: true,
        })
        .unwrap();

    // Context and verify work without any baseline recorded.
    let ctx = runtime.context(unit("textkit")).unwrap();
    assert_eq!(ctx["status"], "discovered");
    assert!(ctx["items"].as_array().unwrap().iter().any(|item| {
        item["category"] == "ata/contract"
            && item["contract"]
                == json!({"category": "new-requirement", "result": "meets-requirement"})
    }));
    let verify = runtime.api().verify(unit("textkit")).unwrap();
    assert!(verify.baseline.is_none());
    assert!(verify.report.no_mismatch());

    // Gate passes without baseline and transitions unit directly from Discovered -> Verified.
    let gate = runtime.api().gate(unit("textkit")).unwrap().event;
    assert!(gate.passed, "{:?}", gate.reasons);
    assert!(gate.baseline.is_none());
    assert!(gate.source_revision.is_none());
    assert_eq!(gate.counts["meets-requirement"], 1);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
}

#[test]
fn open_plan_and_failed_init_do_not_create_state_directory() {
    let fixture = Fixture::new();
    assert!(!fixture.root.join(".ata").exists());

    let store = FsStore::with_key_dir(fixture.root.clone(), fixture.key.clone());
    assert_eq!(
        plan_in(
            store,
            &fixture.root,
            "textkit".into(),
            std::slice::from_ref(&fixture.tools),
            false,
        )
        .unwrap_err()
        .code,
        ErrorCode::NoSession
    );
    assert!(!fixture.root.join(".ata").exists());

    let bad_binding = RoleBinding {
        plugin: "missing-plugin".into(),
        role: "original".into(),
    };
    let good_binding = RoleBinding {
        plugin: TOOL.into(),
        role: "original".into(),
    };
    assert_eq!(
        workspace::resolve(
            &fixture.root,
            &good_binding,
            &good_binding,
            ".ata/out",
            ErrorCode::InvalidRequest,
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidRequest
    );
    assert!(!fixture.root.join(".ata").exists());

    let resolved = workspace::resolve(
        &fixture.root,
        &bad_binding,
        &good_binding,
        "out",
        ErrorCode::InvalidRequest,
    )
    .unwrap();
    assert_eq!(
        bind_in(
            FsStore::with_key_dir(fixture.root.clone(), fixture.key.clone()),
            &fixture.root,
            &bad_binding,
            &good_binding,
            &resolved,
            std::slice::from_ref(&fixture.tools),
            false,
        )
        .err()
        .unwrap()
        .code,
        ErrorCode::RoleFailure
    );
    assert!(!fixture.root.join(".ata").exists());
}

#[test]
fn runtime_into_api_binds_agent_channel_and_enforces_review_guards() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime.api().record(RecordRequest { units: None }).unwrap();

    // Propose a contract so the unit enters review.
    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    let sid = baseline.scenarios[0].scenario_id.clone();
    let contract = json!({
        "schema": "urn:ata-protocol:schema:contract:0",
        "scope": "textkit",
        "version": 1,
        "compare": {"key_order": true, "messages": true},
        "rules": {
            "allow": {
                "category": "may-differ",
                "selector": {"scenario": sid, "path": "after-call:$.result.ok"}
            }
        }
    });
    runtime
        .api()
        .propose(ProposeRequest {
            unit: "textkit".into(),
            contract: contract.to_string(),
            reason: "trigger review phase".into(),
        })
        .unwrap();

    // `into_api()` must hand the orchestrator an agent-restricted handle that enforces review guards.
    let mut api = runtime.into_api();
    assert_eq!(api.discover().unwrap_err().code, ErrorCode::ReviewRequired);
    assert_eq!(
        api.record(RecordRequest {
            units: Some(vec!["textkit".into()])
        })
        .unwrap_err()
        .code,
        ErrorCode::ReviewRequired
    );
    assert_eq!(
        api.gate(unit("textkit")).unwrap_err().code,
        ErrorCode::ReviewRequired
    );
}
