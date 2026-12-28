//! Cross-target gating: an artifact-launched target driver (`{"artifact": "driver"}` +
//! `target_artifact`) gated against a Python original baseline under
//! `targets.<R>.sources.<S>.compare` (`messages: false`, `error_native: false`), catching
//! wrong `x-` error kinds and value mutants without per-unit contract approvals.

use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path};

use ata_host::{MANIFEST_FILE, Tool, ToolSession};
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource};
use ata_types::{
    api::RecordRequest,
    compare::{ComparisonSource, DiffKind, Status},
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    sides::{OriginalSide as _, TargetSide as _},
};

use crate::{call_scenario, unit, write_textkit_package};

const CROSS_TOOL: &str = "textkit-alt";
const ALT_TARGET: &str = "alt";
/// A planted slugify migration defect.
const SLUGIFY_MUTANT: &str = "mutant_m01";
/// A planted wrong-error-kind mutant (emits `x-type-error` instead of `x-value-error`).
const WRONG_ERROR_KIND_MUTANT: &str = "mutant_wrong_err_kind";

const SOURCE_CODEC_PY: &str = r#"import ata_python_function_codec

_ERROR_KINDS = (
    (ValueError, "x-value-error"),
    (TypeError, "x-type-error"),
    (AttributeError, "x-attribute-error"),
    (KeyError, "x-key-error"),
    (ZeroDivisionError, "x-zero-division"),
    (OverflowError, "x-overflow"),
    (IndexError, "x-index-error"),
)


class Codec(ata_python_function_codec.Codec):
    def error_kind(self, exc):
        for exc_type, kind in _ERROR_KINDS:
            if isinstance(exc, exc_type):
                return kind
        return "error"


_CODEC = Codec()
to_value = _CODEC.to_value
from_value = _CODEC.from_value
error_kind = _CODEC.error_kind
"#;

const DISCOVER_PY: &str = r#"import json
import sys

target = json.load(sys.stdin)["session"]["target"]
if target == "alt":
    reply = {"ok": {"units": ["textkit", "textkit-extra"]}}
else:
    reply = {"error": {
        "code": "unsupported_target",
        "message": f"textkit-alt supports target alt only; got {target!r}",
    }}
print(json.dumps(reply))
"#;

const ALT_IMPL_PY: &str = r#"import re
import unicodedata


class AltValueError(Exception):
    error_kind = "x-value-error"


class AltTypeError(Exception):
    error_kind = "x-type-error"


class AltDivByZero(Exception):
    error_kind = "x-zero-division"


_NON_WORD = re.compile(r"[^\w]+")
_TRIM = ".,;:!?\"'()"


def slugify(text, sep="-", *, max_length=None, _mode=""):
    if not isinstance(text, str) or not isinstance(sep, str):
        raise AltTypeError("alt: expected string inputs")
    decomposed = unicodedata.normalize("NFKD", text)
    stripped = "".join(ch for ch in decomposed if not unicodedata.combining(ch))
    parts = [part for part in _NON_WORD.split(stripped.lower()) if part]
    out = sep.join(parts)
    if max_length is not None:
        out = out[:max_length].rstrip(sep)
    if _mode == "mutant_m01":
        return out + "-m01"
    return out


def word_counts(text, min_length=1, _mode=""):
    tally = {}
    for raw in text.split():
        token = raw.strip(_TRIM).lower()
        if len(token) >= min_length:
            tally[token] = tally.get(token, 0) + 1
    return tally


def chunk(items, size, _mode=""):
    if not isinstance(size, int) or isinstance(size, bool):
        raise AltTypeError("alt: size must be an integer")
    if size <= 0:
        if _mode == "mutant_wrong_err_kind":
            raise AltTypeError("alt: wrong error kind for non-positive size")
        raise AltValueError("alt: chunk size must be > 0")
    out = []
    idx = 0
    total = len(items)
    while idx < total:
        out.append(items[idx : idx + size])
        idx += size
    return out


def page_count(total, per_page, _mode=""):
    if per_page == 0:
        raise AltDivByZero("alt: cannot divide by zero")
    return -(-total // per_page)
"#;

const ARTIFACT_DRIVER_PY: &str = r#"#!/usr/bin/env python3
import base64
import contextlib
import importlib.util
import io
import json
import math
import pathlib
import sys

PROTOCOL = "ata-driver-batch/0"
SCHEMA = "urn:ata-protocol:schema:scenario:0"
SAFE_INT = 2**53 - 1
FLOAT_SPECIAL = {"NaN": math.nan, "inf": math.inf, "-inf": -math.inf, "-0": -0.0}

ERROR_KINDS = (
    (ValueError, "x-value-error", "AltValueError"),
    (TypeError, "x-type-error", "AltTypeError"),
    (AttributeError, "x-attribute-error", "AltAttributeError"),
    (KeyError, "x-key-error", "AltKeyError"),
    (ZeroDivisionError, "x-zero-division", "AltDivByZero"),
    (OverflowError, "x-overflow", "AltOverflowError"),
    (IndexError, "x-index-error", "AltIndexError"),
)


def decode(v):
    if v is None or isinstance(v, (bool, int, str)):
        return v
    if isinstance(v, list):
        return [decode(x) for x in v]
    if isinstance(v, dict):
        if "$null" in v:
            return None
        if "$bool" in v:
            return v["$bool"]
        if "$int" in v:
            return int(v["$int"])
        if "$float" in v:
            p = v["$float"]
            return FLOAT_SPECIAL[p] if isinstance(p, str) else float(p)
        if "$string" in v:
            return v["$string"]
        if "$bytes" in v:
            return base64.b64decode(v["$bytes"])
        if "$list" in v:
            return [decode(x) for x in v["$list"]]
        if "$map" in v:
            return {decode(k): decode(val) for k, val in v["$map"]}
    raise ValueError(f"unsupported value: {v!r}")


def encode(obj):
    if obj is None or isinstance(obj, bool):
        return obj
    if isinstance(obj, int):
        return obj if -SAFE_INT <= obj <= SAFE_INT else {"$int": str(obj)}
    if isinstance(obj, float):
        if math.isnan(obj):
            return {"$float": "NaN"}
        if math.isinf(obj):
            return {"$float": "inf" if obj > 0 else "-inf"}
        if obj == 0 and math.copysign(1.0, obj) < 0:
            return {"$float": "-0"}
        return {"$float": obj}
    if isinstance(obj, str):
        return obj
    if isinstance(obj, bytes):
        return {"$bytes": base64.b64encode(obj).decode("ascii")}
    if isinstance(obj, list):
        return [encode(x) for x in obj]
    if isinstance(obj, dict):
        return {"$map": [[encode(k), encode(val)] for k, val in obj.items()]}
    raise ValueError(f"cannot encode {type(obj).__name__}")


def classify_error(exc):
    kind = getattr(type(exc), "error_kind", None)
    if kind is not None:
        return kind, type(exc).__name__, f"alt: {exc}"
    for exc_type, mapped_kind, native in ERROR_KINDS:
        if isinstance(exc, exc_type):
            return mapped_kind, native, f"alt: {exc}"
    return "error", f"Alt{type(exc).__name__}", f"alt: {exc}"


def load_impl(path):
    spec = importlib.util.spec_from_file_location("alt_target_impl", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    impl = None
    mode = ""
    for line in sys.stdin:
        if not line.strip():
            continue
        req = json.loads(line)
        rid = req["id"]
        method = req["method"]
        params = req.get("params", {})
        if method == "initialize":
            workspace = pathlib.Path(__file__).resolve().parent.parent
            impl = load_impl(workspace / "alt" / "impl.py")
            mode_path = workspace / "alt" / "mode.txt"
            if mode_path.is_file():
                mode = mode_path.read_text(encoding="utf-8").strip()
            res = {
                "protocol": PROTOCOL,
                "name": "alt-dispatch",
                "version": "0.1.0",
                "execution": "batch",
                "observations": ["result", "args_after", "stdout", "x-kwargs-after"],
            }
            print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}), flush=True)
        elif method == "execute":
            observations = []
            for sc in params["scenarios"]:
                step = sc["body"]["steps"][0]
                inp = dict(step["input"]["$map"])
                fn_name = inp["fn"]
                args = decode(inp.get("args", []))
                kwargs = decode(inp.get("kwargs", {"$map": []}))
                buf = io.StringIO()
                try:
                    fn = getattr(impl, fn_name)
                    with contextlib.redirect_stdout(buf):
                        ret = fn(*args, **kwargs, _mode=mode)
                    result = {"ok": encode(ret)}
                except Exception as exc:
                    kind, native, message = classify_error(exc)
                    result = {"error": {"kind": kind, "message": message, "native": native}}
                stdout_b64 = base64.b64encode(buf.getvalue().encode("utf-8")).decode("ascii")
                observations.append({
                    "schema": SCHEMA,
                    "scenario_id": sc["scenario_id"],
                    "point": "after-call",
                    "observation": {
                        "result": result,
                        "args_after": encode(args),
                        "stdout": {"$bytes": stdout_b64},
                        "x-kwargs-after": encode(kwargs),
                    },
                })
            print(
                json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"observations": observations, "failures": []}}),
                flush=True,
            )
        elif method == "shutdown":
            print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": None}), flush=True)
            break


if __name__ == "__main__":
    main()
"#;

const PREPARE_PY: &str = r#"import json
import os
from pathlib import Path
import sys

DRIVER_TEMPLATE = Path(__file__).resolve().parent / "artifact-driver.py"


def prepare(session):
    if session["target"] != "alt":
        return {"error": {"code": "unsupported_target", "message": f"unsupported target {session['target']!r}"}}
    workspace = Path(session["workspace"])
    impl = workspace / "alt" / "impl.py"
    if not impl.is_file():
        return {"error": {"code": "missing_artifacts", "message": f"stage target at {impl}"}}

    bin_dir = workspace / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    driver_src = DRIVER_TEMPLATE.read_text(encoding="utf-8")

    artifacts = {"target-impl": "alt/impl.py"}
    mode_file = workspace / "alt" / "mode.txt"
    if mode_file.is_file():
        artifacts["target-mode"] = "alt/mode.txt"

    if sys.platform == "win32":
        script = bin_dir / "driver.py"
        script.write_text(driver_src, encoding="utf-8")
        launcher = bin_dir / "driver.cmd"
        launcher.write_text('@python3 "%~dp0driver.py" %*\r\n', encoding="utf-8")
        artifacts["driver"] = "bin/driver.cmd"
        artifacts["driver-script"] = "bin/driver.py"
    else:
        launcher = bin_dir / "driver"
        launcher.write_text(driver_src, encoding="utf-8")
        os.chmod(launcher, 0o755)
        artifacts["driver"] = "bin/driver"

    return {"ok": {"artifacts": artifacts, "target_artifact": "driver"}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"])))
"#;

fn cross_manifest() -> Json {
    json!({
        "schema": "urn:ata-protocol:schema:manifest:0",
        "name": CROSS_TOOL,
        "version": "0.1.0",
        "operations": {
            "discover": {
                "mode": "own",
                "command": ["python3", "discover.py"],
            }
        },
        "sources": {
            "python": {
                "driver": {
                    "name": "python-function",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": ["python3", {"file": "python-function"}],
                    "files": ["python-function", "default-codec", "source-codec"],
                    "slots": {
                        "module": "textkit.words",
                        "import_root": "src",
                        "value_codec": "source-codec",
                        "observations": ["result", "args_after", "stdout", "x-kwargs-after"],
                    },
                    "env": {
                        "PYTHONHASHSEED": "0",
                        "PYTHONDONTWRITEBYTECODE": "1",
                    },
                }
            }
        },
        "targets": {
            ALT_TARGET: {
                "prepare": {
                    "mode": "own",
                    "command": ["python3", "prepare.py"],
                },
                "driver": {
                    "name": "alt-dispatch",
                    "version": "0.1.0",
                    "execution": "batch",
                    "command": [{"artifact": "driver"}],
                    "files": ["artifact-driver"],
                    "inputs": {"artifacts": ["driver"]},
                    "slots": {
                        "observations": ["result", "args_after", "stdout", "x-kwargs-after"],
                    },
                },
                "files": {
                    "prepare": "prepare.py",
                    "artifact-driver": "artifact-driver.py",
                },
                "sources": {
                    "python": {
                        "compare": {
                            "key_order": true,
                            "messages": false,
                            "error_native": false,
                        }
                    }
                },
            }
        },
        "files": {
            "discover": "discover.py",
            "python-function": "vendor/python-function/driver.py",
            "default-codec": "vendor/python-function/codecs/default.py",
            "source-codec": "codec.py",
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

fn build_cross_pool() -> (String, BTreeMap<String, String>) {
    let cases: [(&str, Json, Option<Json>); 12] = [
        (
            "slugify",
            json!(["a..b", "e\u{301}"]),
            Some(json!({"$map": [["max_length", 42]]})),
        ),
        (
            "slugify",
            json!(["Caf\u{e9} & Tea!", "-"]),
            Some(json!({"$map": [["max_length", 12]]})),
        ),
        ("slugify", json!(["Hello, World!", "_"]), None),
        (
            "word_counts",
            json!(["One, two! one; THREE."]),
            Some(json!({"$map": [["min_length", 1]]})),
        ),
        ("word_counts", json!(["a bb ccc bb", 2]), None),
        ("word_counts", json!(["", 1]), None),
        ("chunk", json!([[1, 2, 3, 4, 5], 2]), None),
        ("chunk", json!([[10, 20], 0]), None),
        ("chunk", json!([[42, 99], -5]), None),
        ("page_count", json!([10, 3]), None),
        ("page_count", json!([0, 5]), None),
        ("page_count", json!([10, 0]), None),
    ];
    let mut pool = String::new();
    let mut functions = BTreeMap::new();
    for (func, args, kwargs) in cases {
        let scenario = call_scenario(func, args, kwargs);
        functions.insert(scenario.scenario_id.clone(), func.to_owned());
        writeln!(pool, "{}", canonical_json(&scenario.to_json()).unwrap()).unwrap();
    }
    (pool, functions)
}

fn install_cross_tool(tool_dir: &Path, pool: &str) {
    fs::create_dir_all(tool_dir).unwrap();
    ata_testkit::install_python_driver(&tool_dir.join("vendor/python-function"));
    fs::write(tool_dir.join("codec.py"), SOURCE_CODEC_PY).unwrap();
    fs::write(tool_dir.join("discover.py"), DISCOVER_PY).unwrap();
    fs::write(tool_dir.join("prepare.py"), PREPARE_PY).unwrap();
    fs::write(tool_dir.join("artifact-driver.py"), ARTIFACT_DRIVER_PY).unwrap();
    fs::write(tool_dir.join("small.jsonl"), pool).unwrap();
    fs::write(
        tool_dir.join(MANIFEST_FILE),
        canonical_json(&cross_manifest()).unwrap(),
    )
    .unwrap();
}

fn stage_alt_target(workspace: &Path) {
    let target = workspace.join("alt");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("impl.py"), ALT_IMPL_PY).unwrap();
}

#[test]
fn cross_target_original_revision_is_invariant_to_target_combination_compare() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    write_textkit_package(&root.join("src/textkit"));
    let workspace = root.join("migrated");
    stage_alt_target(&workspace);

    let (pool, _) = build_cross_pool();
    let tool_a = temp.path().join("tools-a").join(CROSS_TOOL);
    let tool_b = temp.path().join("tools-b").join(CROSS_TOOL);
    install_cross_tool(&tool_a, &pool);
    install_cross_tool(&tool_b, &pool);

    let manifest_a = tool_a.join(MANIFEST_FILE);
    let manifest_b = tool_b.join(MANIFEST_FILE);
    let mut parsed = parse_strict(&fs::read_to_string(&manifest_b).unwrap()).unwrap();
    parsed["targets"][ALT_TARGET]["sources"]["python"]["compare"]["messages"] = json!(true);
    fs::write(&manifest_b, canonical_json(&parsed).unwrap()).unwrap();

    let session = ToolSession {
        root,
        workspace,
        target: ALT_TARGET.into(),
        source: None,
    };
    let original_rev = |path: &Path, id: &str| {
        Tool::load(path.to_path_buf(), CROSS_TOOL.into(), Some(ALT_TARGET))
            .unwrap()
            .original(session.clone())
            .revision(id.into(), "python".into())
            .unwrap()
    };
    let target_rev = |path: &Path, id: &str| {
        Tool::load(path.to_path_buf(), CROSS_TOOL.into(), Some(ALT_TARGET))
            .unwrap()
            .target(session.clone())
            .revision(id.into())
            .unwrap()
    };

    for id in ["textkit", "textkit-extra"] {
        assert_eq!(
            original_rev(&manifest_a, id),
            original_rev(&manifest_b, id),
            "{id}: original revision must not depend on target combination compare"
        );
        assert_ne!(
            target_rev(&manifest_a, id),
            target_rev(&manifest_b, id),
            "{id}: target revision must bind target combination compare"
        );
    }
}

#[test]
fn cross_target_gates_without_approvals_and_catches_wrong_error_kind() {
    let temp = tempfile::tempdir().unwrap();
    let tools = temp.path().join("tools");
    let keys = temp.path().join("keys");
    let (pool, functions) = build_cross_pool();
    let rows = functions.len();
    install_cross_tool(&tools.join(CROSS_TOOL), &pool);

    let root = temp.path().join("project");
    write_textkit_package(&root.join("src/textkit"));
    let workspace = root.join("migrated");
    stage_alt_target(&workspace);

    let config = RuntimeConfig {
        tool_roots: vec![tools],
        allow_direct: false,
        key_dir: Some(keys),
        authority_dir: None,
        separate: false,
        check_budget: std::time::Duration::ZERO,
    };
    let mut runtime = Runtime::init(
        root,
        InitOptions {
            tool: ToolSource::Installed(CROSS_TOOL.into()),
            source: None,
            target: Some(ALT_TARGET.into()),
            workspace: "migrated".into(),
            snapshot: false,
        },
        config,
    )
    .unwrap();
    let discovered: Vec<String> = runtime
        .api()
        .discover()
        .unwrap()
        .units
        .into_iter()
        .map(|u| u.id)
        .collect();
    assert_eq!(discovered, ["textkit", "textkit-extra"]);
    runtime.api().record(RecordRequest { units: None }).unwrap();

    let baseline = runtime.api().baseline(unit("textkit")).unwrap();
    assert_eq!(baseline.observations.len(), rows);

    // With targets.alt.sources.python.compare in the manifest, both units pass compare and gate
    // with no per-unit contract approvals, checking errors by shared x- kinds.
    let compare = runtime.api().compare(unit("textkit")).unwrap();
    assert_eq!(compare.contract_digest, None);
    assert_eq!(compare.comparison_in_force.source, ComparisonSource::Tool);
    assert!(compare.comparison_in_force.settings.key_order);
    assert!(!compare.comparison_in_force.settings.messages);
    assert!(!compare.comparison_in_force.settings.error_native);
    assert!(
        compare.errors_checked_by_kind_only > 0,
        "expected error scenarios to be checked by kind only"
    );
    let mismatched = compare
        .comparison
        .points
        .iter()
        .filter(|point| point.verdict() != Status::Match)
        .map(|point| (&point.scenario_id, &point.point))
        .collect::<Vec<_>>();
    assert!(mismatched.is_empty(), "{mismatched:?}");
    assert_eq!(compare.comparison.points.len(), rows);

    for id in ["textkit", "textkit-extra"] {
        let gated = runtime.api().gate(unit(id)).unwrap();
        assert!(gated.event.passed, "{id}: {:?}", gated.event.reasons);
        assert_eq!(gated.event.contract_digest, None);
        assert_eq!(gated.comparison_in_force.source, ComparisonSource::Tool);
        assert!(gated.errors_checked_by_kind_only > 0, "{id}");
        assert!(
            gated.event.counts["match"] >= rows as u64 + 30,
            "{id}: the recorded inputs and a sealed batch"
        );
        assert_eq!(
            gated.event.target_revision.as_deref(),
            Some(compare.target_revision.as_str())
        );
    }

    // A port that raises the wrong error kind still fails under kind-only comparison.
    let mode_path = workspace.join("alt/mode.txt");
    fs::write(&mode_path, format!("{WRONG_ERROR_KIND_MUTANT}\n")).unwrap();
    let wrong_kind = runtime.api().gate(unit("textkit")).unwrap();
    assert!(!wrong_kind.event.passed);
    let wrong_report = wrong_kind
        .comparison
        .as_ref()
        .expect("wrong error kind reaches comparison");
    let kinds: Vec<_> = wrong_report
        .points
        .iter()
        .flat_map(|point| &point.outcomes)
        .filter(|outcome| outcome.status == Status::Mismatch)
        .flat_map(|outcome| &outcome.differences)
        .map(|difference| (difference.kind, difference.path.as_str()))
        .collect();
    assert!(!kinds.is_empty());
    assert!(
        kinds.iter().all(|(kind, path)| {
            *kind == DiffKind::ErrorKind && !path.ends_with(".result.error.native")
        }),
        "{kinds:?}"
    );

    // Value mutant M01 is still caught as well.
    fs::write(&mode_path, format!("{SLUGIFY_MUTANT}\n")).unwrap();
    let mutant = runtime.api().compare(unit("textkit")).unwrap();
    assert_ne!(mutant.target_revision, compare.target_revision);
    let caught = mutant
        .comparison
        .points
        .iter()
        .filter(|point| point.verdict() == Status::Mismatch)
        .collect::<Vec<_>>();
    assert!(!caught.is_empty(), "{SLUGIFY_MUTANT} was not caught");
    for point in &caught {
        assert_eq!(point.point, "after-call");
        // Inputs that an earlier gate made and revealed have no recorded name.
        if let Some(function) = functions.get(&point.scenario_id) {
            assert_eq!(function, "slugify");
        }
    }
    let gate = runtime.api().gate(unit("textkit")).unwrap().event;
    assert!(!gate.passed);
    assert_eq!(gate.counts["mismatch"], caught.len() as u64);
    assert_eq!(
        gate.target_revision.as_deref(),
        Some(mutant.target_revision.as_str())
    );
}
