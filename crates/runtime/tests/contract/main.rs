//! Behavior contract of `ata-runtime`: end-to-end runs of self-contained fixture tools
//! (`behaviors`, `calc`, `cross_target`, `textkit`) through the embedded runtime.
//!
//! - `behaviors`: gate outcomes for each behavior kind and wrong target.
//! - `changing`: rules proposed for values that change on every run.
//! - `scenarios`: end-to-end scenarios (`calc`, `cross_target`, `textkit`).
//! - `final_check`: sealed inputs are made by the gate, not before; agent answers to additions.
//! - `sealed_inputs`: which sealed inputs are kept, and when making them stops.
//! - `workspace`: gate staging, copy scan and `init` with project files and folders.
//!
//! Here: the `AGENT_RULES` mirror in `docs/agents.md`, and the shared self-contained `textkit`
//! fixture.

mod behaviors;
mod changing;
mod final_check;
mod scenarios;
mod sealed_inputs;
mod workspace;

use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use ata_host::{MANIFEST_FILE, Tool, ToolSession, ToolTarget};
use ata_runtime::{AGENT_RULES, InitOptions, Runtime, RuntimeConfig, ToolSource, open};
use ata_types::{
    api::{
        ApiError, DecideRequest, ProposalRequest, ProposePolicyRequest, RecordRequest, UnitRequest,
    },
    compare::Status,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    scenario::{Outcome, Scenario},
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

const TOOL: &str = "textkit-pyo3";
const SOURCE: &str = "python";
const TARGET: &str = "rust-pyo3";

pub(crate) const TEXTKIT_INIT_PY: &str = r#"from .words import slugify, word_counts, chunk, page_count
from .stack import Stack

__all__ = ["slugify", "word_counts", "chunk", "page_count", "Stack"]
"#;

pub(crate) const TEXTKIT_WORDS_PY: &str = r#"import re
import unicodedata
from typing import Optional

_SEPARATORS = re.compile(r"[^\w]+")


def slugify(text: str, sep: str = "-", *, max_length: Optional[int] = None) -> str:
    normalized = unicodedata.normalize("NFKD", text)
    ascii_only = "".join(c for c in normalized if not unicodedata.combining(c))
    words = [w for w in _SEPARATORS.split(ascii_only.lower()) if w]
    slug = sep.join(words)
    if max_length is not None:
        slug = slug[:max_length].rstrip(sep)
    return slug


def word_counts(text: str, min_length: int = 1) -> dict[str, int]:
    counts: dict[str, int] = {}
    for word in text.split():
        word = word.strip(".,;:!?\"'()").lower()
        if len(word) >= min_length:
            counts[word] = counts.get(word, 0) + 1
    return counts


def chunk(items: list[int], size: int) -> list[list[int]]:
    if size <= 0:
        raise ValueError("size must be positive")
    return [items[i:i + size] for i in range(0, len(items), size)]


def page_count(total: int, per_page: int) -> int:
    return -(-total // per_page)
"#;

pub(crate) const TEXTKIT_STACK_PY: &str = r#"from typing import Optional


class Stack:
    def __init__(self, capacity: int = 8):
        if capacity < 1:
            raise ValueError("capacity must be at least 1")
        self._items: list[str] = []
        self._capacity = capacity

    def push(self, item: str) -> int:
        if len(self._items) >= self._capacity:
            raise OverflowError("stack is full")
        self._items.append(item)
        return len(self._items)

    def pop(self) -> Optional[str]:
        return self._items.pop() if self._items else None

    def peek(self) -> Optional[str]:
        return self._items[-1] if self._items else None

    def size(self) -> int:
        return len(self._items)
"#;

const DISCOVER_PY: &str = r#"import json
import sys

request = json.load(sys.stdin)
target = request["session"]["target"]
if target == "rust-pyo3":
    reply = {"ok": {"units": ["textkit", "textkit-extra"]}}
else:
    reply = {"error": {
        "code": "unsupported_target",
        "message": f"textkit-pyo3 supports target rust-pyo3 only; got {target!r}",
    }}
print(json.dumps(reply))
"#;

const PREPARE_PY: &str = r#"from importlib.machinery import EXTENSION_SUFFIXES
import json
from pathlib import Path
import sys


def error(code, message):
    return {"error": {"code": code, "message": message}}


def package_files(directory, ancestors=frozenset()):
    resolved = directory.resolve(strict=True)
    if resolved in ancestors:
        raise ValueError(f"package directory symlink cycle at {directory}")
    ancestors = ancestors | {resolved}
    for path in sorted(directory.iterdir()):
        if path.name == "__pycache__" and path.is_dir():
            continue
        if path.is_dir():
            yield from package_files(path, ancestors)
        elif path.is_file():
            yield path


def prepare(session):
    target = session["target"]
    if target != "rust-pyo3":
        return error("unsupported_target", f"textkit-pyo3 supports target rust-pyo3 only; got {target!r}")

    out = Path(session["workspace"])
    package = out / "python" / "textkit_rs"
    wrapper = package / "__init__.py"
    candidates = [package / f"_native{suffix}" for suffix in EXTENSION_SUFFIXES]
    native = [path for path in candidates if path.is_file()]
    if len(native) > 1:
        matches = ", ".join(path.name for path in native)
        return error("ambiguous_native", f"multiple importable textkit_rs._native extensions: {matches}")
    if not wrapper.is_file() or not native:
        return error("missing_artifacts", f"stage textkit_rs with __init__.py and one _native extension in {package}")

    try:
        artifacts = {}
        for path in package_files(package):
            relative = path.relative_to(out).as_posix()
            if path == wrapper:
                binding = "target-wrapper"
            elif path == native[0]:
                binding = "target-native"
            else:
                binding = "package-" + path.relative_to(package).as_posix().encode("utf-8").hex()
            artifacts[binding] = relative
    except (OSError, ValueError) as exc:
        return error("invalid_artifacts", str(exc))
    return {"ok": {"artifacts": artifacts}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"])))
"#;

const PREPARE_PYTHON_PY: &str = r#"import json
import sys

json.load(sys.stdin)
print(json.dumps({"ok": {"artifacts": {
    "package": "python/textkit/__init__.py",
    "stack": "python/textkit/stack.py",
    "words": "python/textkit/words.py",
}}}))
"#;

pub(crate) fn write_textkit_package(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("__init__.py"), TEXTKIT_INIT_PY).unwrap();
    fs::write(dir.join("words.py"), TEXTKIT_WORDS_PY).unwrap();
    fs::write(dir.join("stack.py"), TEXTKIT_STACK_PY).unwrap();
}

pub(crate) fn call_scenario(func: &str, args: Json, kwargs: Option<Json>) -> Scenario {
    let mut entries = vec![json!(["fn", func]), json!(["args", args])];
    if let Some(kw) = kwargs {
        entries.push(json!(["kwargs", kw]));
    }
    Scenario::from_body(json!({
        "steps": [{
            "action": "call",
            "input": {"$map": entries},
        }],
        "points": {
            "after-call": {
                "after_step": 0,
                "components": ["result", "args_after", "stdout", "x-kwargs-after"],
            }
        },
    }))
    .unwrap()
}

fn textkit_pool(count: usize) -> String {
    let rows = [
        call_scenario(
            "slugify",
            json!(["a..b", "e\u{301}"]),
            Some(json!({"$map": [["max_length", 42]]})),
        ),
        call_scenario("chunk", json!([[42, 99], -100]), None),
        call_scenario("chunk", json!([[2147483647, -2147483648], 2]), None),
        call_scenario(
            "slugify",
            json!(["Hello World", "-"]),
            Some(json!({"$map": [["max_length", 7]]})),
        ),
        call_scenario(
            "slugify",
            json!(["caf\u{e9} au lait", "_"]),
            Some(json!({"$map": []})),
        ),
    ];
    let mut out = String::new();
    for scenario in rows.iter().take(count) {
        writeln!(out, "{}", canonical_json(&scenario.to_json()).unwrap()).unwrap();
    }
    out
}

fn base_manifest() -> Json {
    let driver = |module: &str, import_root: &str| {
        json!({
            "name": "python-function",
            "version": "0.1.0",
            "execution": "batch",
            "command": ["python3", {"file": "python-function"}],
            "files": ["python-function", "default-codec"],
            "slots": {
                "module": module,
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
        "name": TOOL,
        "version": "0.1.0",
        "operations": {
            "discover": {
                "mode": "own",
                "command": ["python3", "discover.py"],
            }
        },
        "sources": {
            SOURCE: {
                "driver": driver("textkit.words", "src"),
            }
        },
        "targets": {
            TARGET: {
                "prepare": {
                    "mode": "own",
                    "command": ["python3", "prepare.py"],
                },
                "driver": driver("textkit_rs", "python"),
                "files": {"prepare": "prepare.py"},
            }
        },
        "files": {
            "discover": "discover.py",
            "python-function": "vendor/python-function/driver.py",
            "default-codec": "vendor/python-function/codecs/default.py",
            "textkit-pool": "small.jsonl",
            "textkit-extra-pool": "small.jsonl",
        },
        "original_files": {
            "textkit-init": "src/textkit/__init__.py",
            "textkit-words": "src/textkit/words.py",
            "textkit-stack": "src/textkit/stack.py",
        },
        "scenario_pools": {
            "textkit": "textkit-pool",
            "textkit-extra": "textkit-extra-pool",
        },
    })
}

struct Fixture {
    root: PathBuf,
    tools: PathBuf,
    workspace: PathBuf,
    key: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let tools = temp.path().join("tools");
        let workspace = root.join("migrated");
        write_textkit_package(&root.join("src/textkit"));
        fs::create_dir_all(&workspace).unwrap();
        Self {
            root,
            tools,
            workspace,
            key: temp.path().join("keys"),
            _temp: temp,
        }
    }

    fn install_tool(&self, python_target: bool) {
        let tool = self.tools.join(TOOL);
        fs::create_dir_all(&tool).unwrap();
        fs::write(tool.join("discover.py"), DISCOVER_PY).unwrap();
        fs::write(tool.join("prepare.py"), PREPARE_PY).unwrap();
        ata_testkit::install_python_driver(&tool.join("vendor/python-function"));
        fs::write(tool.join("small.jsonl"), textkit_pool(3)).unwrap();

        let mut manifest = base_manifest();
        if python_target {
            // Exercise the tool's discovery and real driver with the standard
            // value codec on a Python target staged in the workspace.
            write_textkit_package(&self.workspace.join("python/textkit"));
            fs::write(tool.join("prepare-python.py"), PREPARE_PYTHON_PY).unwrap();
            let target = &mut manifest["targets"][TARGET];
            target["prepare"]["command"][1] = json!("prepare-python.py");
            target["files"]["prepare"] = json!("prepare-python.py");
            target["driver"]["slots"]["module"] = json!("textkit.words");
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
            source: None,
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
    fs::write(tool.join("small.jsonl"), textkit_pool(5)).unwrap();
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
