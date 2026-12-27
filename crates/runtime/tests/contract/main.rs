//! Behavior contract of `ata-runtime`: end-to-end runs of real tools (`behaviors`, `calc`,
//! `textkit-go`, `textkit-pyo3`) through the embedded runtime, and the agent context it builds.
//!
//! - `behaviors`: `tools/behaviors` gate outcomes for each behavior kind and wrong target.
//! - `context`: agent context projection, tool contributions, and checker identities.
//! - `scenarios`: tool scenarios per tool (`calc`, `textkit-go`, `textkit-pyo3`).
//! - `final_check`: sealed inputs are made by the gate, not before; agent answers to additions.
//! - `sealed_inputs`: which sealed inputs are kept, and when making them stops.
//! - `workspace`: gate staging, copy scan and `init` with project files and folders.
//!
//! Here: the `AGENT_RULES` mirror in `docs/agents.md`, and the shared checkout paths, file copying
//! and installed `textkit-pyo3` fixture.

mod behaviors;
mod context;
mod final_check;
mod scenarios;
mod sealed_inputs;
mod workspace;

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use ata_host::{MANIFEST_FILE, Tool, ToolSession, ToolTarget};
use ata_runtime::{AGENT_RULES, InitOptions, Runtime, RuntimeConfig, ToolSource, open};
use ata_types::{
    api::{
        ApiError, DecideRequest, ProposalRequest, ProposePolicyRequest, RecordRequest, UnitRequest,
    },
    compare::Status,
    json::{canonical_json, parse_strict, serde_json::json},
    scenario::Outcome,
    sides::TargetSide as _,
};

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn agents_doc_repeats_agent_rules_verbatim() {
    let doc = fs::read_to_string(checkout().join("docs/agents.md")).unwrap();
    assert!(
        doc.contains(AGENT_RULES),
        "docs/agents.md must contain AGENT_RULES verbatim"
    );
}

fn unit(id: &str) -> UnitRequest {
    UnitRequest { unit: id.into() }
}

fn copy_files(source: &Path, dest: &Path, files: &[&str]) {
    fs::create_dir_all(dest).unwrap();
    for file in files {
        fs::copy(source.join(file), dest.join(file)).unwrap();
    }
}

const TOOL: &str = "textkit-pyo3";
const SOURCE: &str = "python";
const TARGET: &str = "rust-pyo3";
const ORIGINAL_FILES: [&str; 3] = ["__init__.py", "stack.py", "words.py"];

struct Fixture {
    root: PathBuf,
    tools: PathBuf,
    workspace: PathBuf,
    key: PathBuf,
    original: PathBuf,
    source_tool: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let tools = temp.path().join("tools");
        let workspace = root.join("migrated");
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let original = checkout.join("drivers/python-function/tests/fixtures/textkit/src/textkit");
        let source_tool = checkout.join("tools").join(TOOL);
        copy_files(&original, &root.join("src/textkit"), &ORIGINAL_FILES);
        fs::create_dir_all(&workspace).unwrap();
        Self {
            root,
            tools,
            workspace,
            key: temp.path().join("keys"),
            original,
            source_tool,
            _temp: temp,
        }
    }

    fn install_tool(&self, python_target: bool) {
        let tool = self.tools.join(TOOL);
        copy_files(&self.source_tool, &tool, &["discover.py", "prepare.py"]);
        let vendor_source = self.source_tool.join("vendor/python-function");
        let vendor_target = tool.join("vendor/python-function");
        copy_files(&vendor_source, &vendor_target, &["driver.py"]);
        copy_files(
            &vendor_source.join("codecs"),
            &vendor_target.join("codecs"),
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
        manifest["files"]["textkit-extra-pool"] = json!("small.jsonl");
        if python_target {
            // Exercise the actual tool's discovery and real driver with the standard
            // value codec, not an imitation of the native target or a runner fallback.
            copy_files(
                &self.original,
                &self.workspace.join("python/textkit"),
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
            let target = &mut manifest["targets"][TARGET];
            target["prepare"]["command"][1] = json!("prepare-python.py");
            target["files"]["prepare"] = json!("prepare-python.py");
            target["driver"]["slots"]["module"] = json!("textkit.words");
            for (section, name) in [("sources", SOURCE), ("targets", TARGET)] {
                let driver = &mut manifest[section][name]["driver"];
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

    fn init(&self, target: Option<&str>) -> Result<Runtime, ApiError> {
        Runtime::init(
            self.root.clone(),
            InitOptions {
                tool: ToolSource::Installed(TOOL.into()),
                source: None,
                target: target.map(str::to_owned),
                workspace: "migrated".into(),
                snapshot: false,
            },
            self.config(),
        )
    }

    fn open(&self) -> Runtime {
        open(self.root.clone(), self.config()).unwrap()
    }

    fn runtime(&self) -> Runtime {
        let mut runtime = self.init(None).unwrap();
        runtime.api().discover().unwrap();
        runtime
    }

    fn target(&self) -> ToolTarget {
        Tool::load(
            self.tools.join(TOOL).join(MANIFEST_FILE),
            TOOL.into(),
            Some(TARGET),
        )
        .unwrap()
        .target(ToolSession {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
            target: TARGET.into(),
        })
    }

    fn run(&self) -> String {
        let mut runtime = self.init(Some(TARGET)).unwrap();
        let units: Vec<String> = runtime
            .api()
            .discover()
            .unwrap()
            .units
            .into_iter()
            .map(|u| u.id)
            .collect();
        assert_eq!(units, ["textkit", "textkit-extra"]);
        runtime.api().record(RecordRequest { units: None }).unwrap();
        let baseline = runtime.api().baseline(unit("textkit")).unwrap();
        assert_eq!(baseline.observations.len(), 3);
        assert!(
            matches!(&baseline.observations[0].observation.result, Some(Outcome::Ok(value)) if value.to_json() == "ae\u{301}b")
        );
        assert!(
            matches!(&baseline.observations[1].observation.result, Some(Outcome::Error(info)) if info.kind == "error" && info.native.as_deref() == Some("ValueError"))
        );
        let compare = runtime.api().compare(unit("textkit")).unwrap();
        assert_eq!(
            compare
                .comparison
                .points
                .iter()
                .map(|point| point.verdict())
                .collect::<Vec<_>>(),
            [Status::Match; 3]
        );
        for id in ["textkit", "textkit-extra"] {
            let event = runtime.api().gate(unit(id)).unwrap().event;
            assert!(event.passed, "{id}: {:?}", event.reasons);
            assert!(event.counts["match"] >= 3 + 30);
            assert_eq!(
                event.target_revision.as_deref(),
                Some(compare.target_revision.as_str())
            );
        }
        compare.target_revision
    }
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
    let target = &mut manifest["targets"][TARGET];
    target["files"]["checker"] = json!("checker.py");
    target["checkers"] = json!({
        "target-checker": {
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

/// The installed `target-checker` checker pinned as a gate policy expects it.
fn target_checker_pin(fixture: &Fixture) -> ata_types::json::serde_json::Value {
    let identity = fixture.target().checkers().unwrap().remove(0);
    assert_eq!(identity.name, "target-checker");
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
    let digest_str = proposal.artifact().unwrap().to_owned();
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

const CHECKER_SCRIPT_OK: &str = r#"
import json, pathlib, sys
req = json.load(sys.stdin)
cap = req["slots"].get("capture")
if cap:
    pathlib.Path(cap).write_text(json.dumps(req, sort_keys=True), encoding="utf-8")
print(json.dumps({"ok": {"claim": "target verified", "status": "pass"}}))
"#;
