use std::sync::Mutex;

use ata_types::{
    api::{
        AgentUnitState, DecideRequest, ProposalRequest, ProposePolicyRequest, ProposeRequest,
        RecordRequest, UnitRequest, UnitStatus,
    },
    compare::{CompareReport, Diff, DiffKind, Outcome as CompareOutcome, PointReport, Status},
    contract::Category,
    json::{canonical_json, digest, parse_strict, serde_json::json},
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
        manifest["files"]["textkit-hidden-pool"] = json!("small.jsonl");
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
        let source = SideBinding {
            tool: TOOL.into(),
            side: "original".into(),
        };
        let target = SideBinding {
            tool: TOOL.into(),
            side: target_role.into(),
        };
        let mut kernel = self.open(&source, &target);
        kernel
            .init(InitRequest {
                original: source,
                target,
                out: "out".into(),
            })
            .unwrap();
        kernel
    }

    fn open(&self, source: &SideBinding, target: &SideBinding) -> Kernel {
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
        let source = SideBinding {
            tool: TOOL.into(),
            side: "original".into(),
        };
        let target = SideBinding {
            tool: TOOL.into(),
            side: target_role.into(),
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
                original: source,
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

    /// Rebind the saved session to the installed tools, as a new `ata` process does.
    fn reopen(&self, session: Session) -> Runtime {
        let (kernel, original) = bind_in(
            FsStore::with_key_dir(self.root.clone(), self.key.clone()),
            &self.root,
            &session.original,
            &session.target,
            &self.out,
            std::slice::from_ref(&self.tools),
            false,
        )
        .unwrap();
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
        assert_eq!(units, ["textkit", "textkit-hidden"]);
        kernel.record(RecordRequest { units: None }).unwrap();
        let baseline = kernel.baseline(unit("textkit")).unwrap();
        assert_eq!(baseline.observations.len(), 3);
        assert!(
            matches!(&baseline.observations[0].observation.result, Some(Outcome::Ok(value)) if value.to_json() == "ae\u{301}b")
        );
        assert!(
            matches!(&baseline.observations[1].observation.result, Some(Outcome::Error(info)) if info.kind == "error" && info.native.as_deref() == Some("ValueError"))
        );
        let compare = kernel.compare(unit("textkit")).unwrap();
        assert_eq!(
            compare
                .report
                .points
                .iter()
                .map(|point| point.verdict())
                .collect::<Vec<_>>(),
            [Status::Match; 3]
        );
        for id in ["textkit", "textkit-hidden"] {
            let event = kernel.gate(unit(id)).unwrap().event;
            assert!(event.passed, "{id}: {:?}", event.reasons);
            assert_eq!(event.counts["match"], 3);
            assert_eq!(
                event.target_revision.as_deref(),
                Some(compare.target_revision.as_str())
            );
        }
        compare.target_revision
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
        &SideBinding {
            tool: TOOL.into(),
            side: "original".into(),
        },
        &SideBinding {
            tool: TOOL.into(),
            side: "rust-pyo3".into(),
        },
        &fixture.out,
        std::slice::from_ref(&fixture.tools),
        false,
    )
    .unwrap();
    let session = kernel
        .init(InitRequest {
            original: SideBinding {
                tool: TOOL.into(),
                side: "original".into(),
            },
            target: SideBinding {
                tool: TOOL.into(),
                side: "rust-pyo3".into(),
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
                "schema":"urn:ata-protocol:schema:contract:1", "unit":"textkit",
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

    // A locally built PyO3 `textkit_rs` package (rust-anything 47d5302's port); CI has none.
    let package = env::var_os("ATA_TEXTKIT_NATIVE").map(PathBuf::from);
    let Some(package) =
        package.filter(|path| NATIVE_FILES.iter().all(|name| path.join(name).is_file()))
    else {
        eprintln!(
            "skipping native textkit port: set ATA_TEXTKIT_NATIVE to a built textkit_rs package"
        );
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
    let source = SideBinding {
        tool: TOOL.into(),
        side: "original".into(),
    };
    let target = SideBinding {
        tool: TOOL.into(),
        side: "rust-pyo3".into(),
    };
    let changed = native
        .open(&source, &target)
        .compare(unit("textkit"))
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
    let binding = SideBinding {
        tool: TOOL.into(),
        side: "original".into(),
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
    let mut paths = kernel.files(unit("textkit")).unwrap().files;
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
    let err = kernel.files(unit("textkit")).unwrap_err();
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
        original: SideBinding {
            tool: "p".into(),
            side: "original".into(),
        },
        target: SideBinding {
            tool: "p".into(),
            side: "port".into(),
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
        failures: vec![("hidden-id".into(), "secret internal failure".into())],
        unapplied: Vec::new(),
        warnings: vec!["internal warning".into()],
    };
    let envelope = context::envelope(&session, state, Some(Ok(report)), &[]).unwrap();
    let canonical = canonical_json(&envelope).unwrap();
    assert!(!canonical.contains("hidden-id"));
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
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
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
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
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

    // Context and compare work without any baseline recorded.
    let ctx = runtime.context(unit("textkit")).unwrap();
    assert_eq!(ctx["status"], "discovered");
    assert!(ctx["items"].as_array().unwrap().iter().any(|item| {
        item["category"] == "ata/contract"
            && item["contract"]
                == json!({"category": "new-requirement", "result": "meets-requirement"})
    }));
    let compare = runtime.api().compare(unit("textkit")).unwrap();
    assert!(compare.baseline.is_none());
    assert!(compare.report.no_mismatch());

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

    let bad_binding = SideBinding {
        tool: "missing-tool".into(),
        side: "original".into(),
    };
    let good_binding = SideBinding {
        tool: TOOL.into(),
        side: "original".into(),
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
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": "textkit",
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

fn install_checker_fixture(fixture: &Fixture, script_body: &str, capture: Option<&Path>) {
    fixture.install_tool(true);
    let tool = fixture.tools.join(TOOL);
    let pool = fs::read_to_string(fixture.source_tool.join("pools/textkit.jsonl")).unwrap();
    let five = pool
        .split_terminator('\n')
        .take(5)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(tool.join("small.jsonl"), five).unwrap();
    fs::write(tool.join("checker.py"), script_body).unwrap();

    let manifest_path = tool.join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["files"]["checker"] = json!("checker.py");
    manifest["components"]["checkers"] = json!({
        "port-checker": {
            "version": "1.0.0",
            "command": ["python3", "checker.py"],
            "files": ["checker"],
            "inputs": {"artifacts": ["words"]},
            "slots": {
                "capture": capture.map(|p| p.to_str().unwrap()).unwrap_or("")
            }
        }
    });
    fs::write(manifest_path, canonical_json(&manifest).unwrap()).unwrap();
}

/// The installed `port-checker` checker pinned as a gate policy expects it.
fn port_checker_pin(fixture: &Fixture) -> ata_types::json::serde_json::Value {
    let tool = Tool::load(fixture.tools.join(TOOL).join(MANIFEST_FILE), TOOL.into()).unwrap();
    let identity = tool
        .target(ToolSession {
            root: fixture.root.clone(),
            out: fixture.out.clone(),
            original: "original".into(),
            target: "rust-pyo3".into(),
        })
        .checkers()
        .unwrap()
        .remove(0);
    assert_eq!(identity.name, "port-checker");
    json!({"name": identity.name, "digest": identity.digest})
}

fn approve_policy(
    runtime: &mut Runtime,
    unit_id: &str,
    policy: &ata_types::json::serde_json::Value,
) -> String {
    let proposal = runtime
        .api()
        .propose_policy(ProposePolicyRequest {
            unit: unit_id.into(),
            policy: policy.to_string(),
            reason: "e2e hidden policy".into(),
        })
        .unwrap()
        .proposal;
    let digest_str = proposal.artifact().to_owned();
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
    digest_str
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

const CHECKER_SCRIPT_OK: &str = r#"
import json, pathlib, sys
req = json.load(sys.stdin)
cap = req["slots"].get("capture")
if cap:
    pathlib.Path(cap).write_text(json.dumps(req, sort_keys=True), encoding="utf-8")
print(json.dumps({"ok": {"claim": "port verified", "status": "pass"}}))
"#;

#[test]
fn hidden_and_configured_checker_pass_with_disk_level_secrecy() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    let capture = fixture._temp.path().join("checker-request.json");
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, Some(&capture));

    let mut runtime = fixture.runtime("rust-pyo3");
    let rec = runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let baseline_digest = rec.recorded[0].baseline.clone();
    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    assert_eq!(baseline.scenarios.len(), 5);
    let mut all_ids: Vec<String> = baseline
        .scenarios
        .iter()
        .map(|s| s.scenario_id.clone())
        .collect();
    all_ids.sort();

    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 1,
        "hidden": 2,
        "checks": {
            "port-check": {
                "kind": "x-port-check",
                "checker": port_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["manifest", "baseline-set", "prepared.words"]
            }
        }
    });
    let policy_digest = approve_policy(&mut runtime, "textkit", &policy);

    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);
    assert_eq!(gate.event.policy.as_deref(), Some(policy_digest.as_str()));
    assert_eq!(gate.event.counts["match"], 5);

    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Verified);
    assert_eq!(
        status.units[0].policy.as_deref(),
        Some(policy_digest.as_str())
    );

    // Check checker received exact checker-request:0 with all 5 sorted scenario_ids and no arm membership.
    let captured = parse_strict(&fs::read_to_string(&capture).unwrap()).unwrap();
    assert_eq!(
        captured["schema"],
        "urn:ata-protocol:schema:checker-request:0"
    );
    assert_eq!(captured["check"], "port-check");
    assert_eq!(captured["kind"], "x-port-check");
    assert_eq!(captured["scenario_ids"], json!(all_ids));
    assert!(captured.get("arm").is_none());
    assert!(captured.get("hidden").is_none());
    assert_eq!(captured["bound"]["baseline-set"], baseline_digest);
    let manifest_bytes = fs::read(fixture.tools.join(TOOL).join(MANIFEST_FILE)).unwrap();
    let manifest_json = parse_strict(std::str::from_utf8(&manifest_bytes).unwrap()).unwrap();
    let manifest_digest = digest(canonical_json(&manifest_json).unwrap());
    assert_eq!(captured["bound"]["manifest"], manifest_digest);
    let words_bytes = fs::read(fixture.out.join("python/textkit/words.py")).unwrap();
    assert_eq!(captured["bound"]["prepared.words"], digest(words_bytes));
    assert_eq!(
        captured["bindings"]["artifacts"]["words"],
        fixture
            .out
            .join("python/textkit/words.py")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert!(captured["bindings"]["files"].get("checker").is_some());

    // Check public evidence report in .ata/objects/.
    let report_digest = gate.event.report.as_deref().unwrap();
    let report_hex = &report_digest[7..];
    let public_report_text =
        fs::read_to_string(fixture.root.join(".ata/objects").join(report_hex)).unwrap();
    let public_report = parse_strict(&public_report_text).unwrap();
    assert_eq!(public_report["independence"]["hidden"]["status"], "used");
    let arms = public_report["arms"].as_array().unwrap();
    assert_eq!(arms.len(), 2);
    assert_eq!(arms[0]["kind"], "visible");
    assert_eq!(arms[0]["counts"]["match"], 3);
    assert_eq!(arms[0]["points"].as_array().unwrap().len(), 3);
    assert_eq!(arms[1]["kind"], "hidden");
    assert_eq!(arms[1]["counts"]["match"], 2);
    assert_eq!(arms[1]["points"], json!([]));
    let items = public_report["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["check"], "port-check");
    assert_eq!(items[0]["kind"], "x-port-check");
    assert_eq!(items[0]["checker"], captured["checker"]);
    assert_eq!(items[0]["bound"], captured["bound"]);
    assert_eq!(items[0]["status"], "pass");

    // Disk-level secrecy scan: read private bundle from external key_dir/.private/<scope>/gate-<report_hex>.
    let canonical_root = fixture.root.canonicalize().unwrap();
    let scope_hash = digest(canonical_root.as_os_str().as_encoded_bytes());
    let private_key = format!("gate-{report_hex}");
    let private_path = fixture
        .key
        .join(".private")
        .join(&scope_hash[7..])
        .join(&private_key);
    assert!(
        private_path.is_file(),
        "expected external private bundle at {}",
        private_path.display()
    );
    assert!(!private_path.starts_with(&canonical_root));
    let bundle = parse_strict(&fs::read_to_string(&private_path).unwrap()).unwrap();
    let hidden_ids: Vec<String> = bundle["hidden_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(hidden_ids.len(), 2);
    assert_eq!(
        bundle["full_report"]["arms"][1]["points"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&private_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Scan every file under <repo>/.ata/ (excluding the baseline object itself).
    let baseline_obj_path = fixture
        .root
        .join(".ata/objects")
        .join(&baseline_digest[7..]);
    let mut ata_files = Vec::new();
    collect_files(&fixture.root.join(".ata"), &mut ata_files);
    assert!(!ata_files.is_empty());
    let key_dir_str = fixture.key.to_str().unwrap();
    for path in ata_files {
        if path == baseline_obj_path {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for hidden_id in &hidden_ids {
            assert!(
                !text.contains(hidden_id),
                "hidden scenario_id {hidden_id} leaked into {}",
                path.display()
            );
        }
        assert!(
            !text.contains(".private"),
            "private path leaked into {}",
            path.display()
        );
        assert!(
            !text.contains(&private_key),
            "private key {private_key} leaked into {}",
            path.display()
        );
        assert!(
            !text.contains(key_dir_str),
            "key_dir leaked into {}",
            path.display()
        );
    }
}

#[test]
fn failing_external_check_rejects_matching_port() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    install_checker_fixture(
        &fixture,
        r#"
import json, sys
sys.stdin.read()
print(json.dumps({"ok": {"claim": "lint check failed", "status": "fail"}}))
"#,
        None,
    );
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 1,
        "hidden": 2,
        "checks": {
            "lint": {
                "kind": "x-lint",
                "checker": port_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["manifest", "prepared.words"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);

    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!gate.event.passed);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
}

#[test]
fn passing_differential_external_check_never_clears_behavioral_mismatch() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, None);
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 1,
        "hidden": 1,
        "checks": {
            "ext-diff": {
                "kind": "differential",
                "checker": port_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["manifest", "baseline-set"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);

    let words = fixture.out.join("python/textkit/words.py");
    let orig = fs::read_to_string(&words).unwrap();
    fs::write(
        &words,
        format!("{orig}\ndef slugify(*args, **kwargs):\n    return 'mismatch'\n"),
    )
    .unwrap();

    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!gate.event.passed);
    let report_hex = &gate.event.report.as_deref().unwrap()[7..];
    let report = parse_strict(
        &fs::read_to_string(fixture.root.join(".ata/objects").join(report_hex)).unwrap(),
    )
    .unwrap();
    assert_eq!(report["items"][0]["status"], "pass");
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
}

#[test]
fn invalid_checker_fails_gate_and_mutated_checker_invalidates_verified() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    install_checker_fixture(
        &fixture,
        "import sys; sys.stdin.read(); print('{bad')\n",
        None,
    );
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = |version: u64| {
        json!({
            "schema": "urn:ata-protocol:schema:policy:1",
            "unit": "textkit",
            "version": version,
            "hidden": 2,
            "checks": {
                "port-check": {
                    "kind": "x-port-check",
                    "checker": port_checker_pin(&fixture),
                    "scenarios": "selection",
                    "bound": ["manifest", "prepared.words"]
                }
            }
        })
    };
    approve_policy(&mut runtime, "textkit", &policy(1));

    // Invalid checker output fails the gate cleanly.
    let failed_gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!failed_gate.event.passed);
    let report_hex = &failed_gate.event.report.as_deref().unwrap()[7..];
    let failed_report = parse_strict(
        &fs::read_to_string(fixture.root.join(".ata/objects").join(report_hex)).unwrap(),
    )
    .unwrap();
    assert_eq!(failed_report["items"][0]["status"], "not-run");

    // Replacing the checker after approval fails the gate without running it.
    let checker_path = fixture.tools.join(TOOL).join("checker.py");
    fs::write(&checker_path, CHECKER_SCRIPT_OK).unwrap();
    let swapped_gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!swapped_gate.event.passed);
    assert!(
        swapped_gate
            .event
            .reasons
            .iter()
            .any(|r| r.starts_with("check \"port-check\" pins checker \"port-checker\" at ")),
        "{:?}",
        swapped_gate.event.reasons
    );

    // Approving the new checker identity passes the gate.
    approve_policy(&mut runtime, "textkit", &policy(2));
    let passed_gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(passed_gate.event.passed, "{:?}", passed_gate.event.reasons);
    assert_eq!(
        runtime
            .api()
            .status(StatusRequest {
                unit: Some("textkit".into()),
            })
            .unwrap()
            .units[0]
            .status,
        UnitStatus::Verified
    );

    let tool = Tool::load(fixture.tools.join(TOOL).join(MANIFEST_FILE), TOOL.into()).unwrap();
    let target = tool.target(ToolSession {
        root: fixture.root.clone(),
        out: fixture.out.clone(),
        original: "original".into(),
        target: "rust-pyo3".into(),
    });
    let before_digest = target.checkers().unwrap()[0].digest.clone();

    // Mutating the checker implementation file invalidates Verified and changes checker digest.
    fs::write(&checker_path, format!("{CHECKER_SCRIPT_OK}# modified\n")).unwrap();
    let after_digest = target.checkers().unwrap()[0].digest.clone();
    assert_ne!(before_digest, after_digest);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
    assert!(
        status.units[0]
            .reasons
            .iter()
            .any(|r| r.contains("target revision changed since gate")),
        "{:?}",
        status.units[0].reasons
    );
}

#[test]
fn policy_update_invalidates_prior_passing_gate() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, None);
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let v1 = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 1,
        "hidden": 2
    });
    approve_policy(&mut runtime, "textkit", &v1);
    assert!(runtime.api().gate(unit("textkit")).unwrap().event.passed);
    assert_eq!(
        runtime
            .api()
            .status(StatusRequest {
                unit: Some("textkit".into()),
            })
            .unwrap()
            .units[0]
            .status,
        UnitStatus::Verified
    );

    let v2 = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 2,
        "hidden": 1
    });
    approve_policy(&mut runtime, "textkit", &v2);
    let status = runtime
        .api()
        .status(StatusRequest {
            unit: Some("textkit".into()),
        })
        .unwrap();
    assert_eq!(status.units[0].status, UnitStatus::Recorded);
    assert!(
        status.units[0]
            .reasons
            .iter()
            .any(|r| r.contains("policy changed since gate")),
        "{:?}",
        status.units[0].reasons
    );
}

#[test]
fn editing_checker_command_after_approval_fails_gate() {
    let _serial = PROCESS_TEST.lock().unwrap();
    let fixture = Fixture::new();
    install_checker_fixture(
        &fixture,
        r#"
import json, sys
sys.stdin.read()
print(json.dumps({"ok": {"claim": "lint check failed", "status": "fail"}}))
"#,
        None,
    );
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 1,
        "checks": {
            "lint": {
                "kind": "x-lint",
                "checker": port_checker_pin(&fixture),
                "scenarios": "selection",
                "bound": ["prepared.words"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);
    assert!(!runtime.api().gate(unit("textkit")).unwrap().event.passed);
    let session = runtime.session().clone();
    drop(runtime);

    // Swap the approved command for one that always passes; its files stay untouched.
    let manifest_path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["components"]["checkers"]["port-checker"]["command"] = json!([
        "python3",
        "-c",
        "import sys; sys.stdin.read(); print('{\"ok\":{\"claim\":\"ok\",\"status\":\"pass\"}}')"
    ]);
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    let mut runtime = fixture.reopen(session);
    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!gate.event.passed);
    assert!(
        gate.event
            .reasons
            .iter()
            .any(|r| r.starts_with("check \"lint\" pins checker \"port-checker\" at ")),
        "{:?}",
        gate.event.reasons
    );
}

#[test]
fn runtime_checkers_and_context_expose_policy_accepted_identities() {
    let _serial = PROCESS_TEST.lock().unwrap();

    // Zero-checker tool: Runtime::checkers() is empty and data.ata.checkers is omitted.
    let empty_fixture = Fixture::new();
    empty_fixture.install_tool(true);
    let mut empty_runtime = empty_fixture.runtime("rust-pyo3");
    assert!(empty_runtime.checkers().unwrap().is_empty());
    let empty_ctx = empty_runtime.context(unit("textkit")).unwrap();
    assert!(empty_ctx["data"]["ata"].get("checkers").is_none());
    drop(empty_runtime);

    // Tool with a declared checker: Runtime::checkers() and ata_context expose the exact
    // {name, version, digest} identity accepted by a gate policy.
    let fixture = Fixture::new();
    install_checker_fixture(&fixture, CHECKER_SCRIPT_OK, None);
    let mut runtime = fixture.runtime("rust-pyo3");
    runtime
        .api()
        .record(RecordRequest {
            units: Some(vec!["textkit".into()]),
        })
        .unwrap();

    let checkers = runtime.checkers().unwrap();
    assert_eq!(checkers.len(), 1);
    assert_eq!(checkers[0].name, "port-checker");
    assert_eq!(checkers[0].version, "1.0.0");
    assert!(checkers[0].digest.starts_with("sha256:"));

    let ctx = runtime.context(unit("textkit")).unwrap();
    assert_eq!(
        ctx["data"]["ata"]["checkers"],
        json!([{
            "name": checkers[0].name,
            "version": checkers[0].version,
            "digest": checkers[0].digest,
        }])
    );

    let from_ctx = &ctx["data"]["ata"]["checkers"][0];
    let policy = json!({
        "schema": "urn:ata-protocol:schema:policy:1",
        "unit": "textkit",
        "version": 1,
        "checks": {
            "port-check": {
                "kind": "x-port-check",
                "checker": {
                    "name": from_ctx["name"],
                    "digest": from_ctx["digest"],
                },
                "scenarios": "selection",
                "bound": ["prepared.words"]
            }
        }
    });
    approve_policy(&mut runtime, "textkit", &policy);
    let gate = runtime.api().gate(unit("textkit")).unwrap();
    assert!(gate.event.passed, "{:?}", gate.event.reasons);

    // If target.checkers() fails during context() (e.g., manifest edited on disk after load),
    // the error is sanitized rather than leaking raw manifest paths or diagnostics.
    let manifest_path = fixture.tools.join(TOOL).join(MANIFEST_FILE);
    let mut manifest = parse_strict(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["version"] = json!("9.9.9");
    fs::write(&manifest_path, canonical_json(&manifest).unwrap()).unwrap();

    let err = runtime.context(unit("textkit")).unwrap_err();
    assert_eq!(err.code, ErrorCode::RoleFailure);
    assert_eq!(
        err.message,
        "A tool operation failed. See the user-facing ATA diagnostics."
    );
}
