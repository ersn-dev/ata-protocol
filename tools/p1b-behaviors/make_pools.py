"""Generate canonical scenario pools and migration contract for `tools/p1b-behaviors`.

Run from anywhere: `python3 tools/p1b-behaviors/make_pools.py`
Check staleness:   `python3 tools/p1b-behaviors/make_pools.py --check`
"""

import hashlib
import importlib.util
import json
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
CODEC_PATH = HERE.parents[1] / "drivers" / "python-function" / "codecs" / "default.py"
POINTS = {
    "after-call": {
        "after_step": 0,
        "components": ["result", "args_after", "stdout", "x-kwargs-after"],
    }
}
SCENARIO_SCHEMA = "urn:ata-protocol:schema:scenario:0"
CONTRACT_SCHEMA = "urn:ata-protocol:schema:contract:0"


def load_codec():
    spec = importlib.util.spec_from_file_location("p1b_default_codec", CODEC_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def make_scenario(codec, fn, args, kwargs=None):
    call = {"fn": fn, "args": args}
    if kwargs is not None:
        call["kwargs"] = kwargs
    body = {"steps": [{"action": "call", "input": codec.to_value(call)}], "points": POINTS}
    canonical_body = codec.canonical_text(body)
    sid = "sha256:" + hashlib.sha256(canonical_body.encode("utf-8")).hexdigest()
    record = {"schema": SCENARIO_SCHEMA, "scenario_id": sid, "body": json.loads(canonical_body)}
    return sid, codec.canonical_text(record)


def build_artifacts(codec):
    visible_specs = [
        ("err_ok", "parse_pair", [" Env = prod "], None),
        ("err_val", "parse_pair", ["no-equals"], None),
        ("err_key", "parse_pair", ["env="], None),
        ("err_type", "parse_pair", [123], None),
        ("err_msg", "parse_pair", ["   =val"], None),
        ("mut_ok", "mutate_batch", [[" Alpha ", " Beta "]], {"meta": {"count": 0}, "prefix": "tag"}),
        ("mut_exc", "mutate_batch", [["one", "!", "two"], {"count": 0}], None),
        (
            "coll",
            "transform_records",
            [[
                {"id": 10, "tag": " Core ", "labels": ["A ", " B"], "rank": 7},
                {"id": "b", "tag": "Edge", "labels": ["C"], "rank": 2},
            ]],
            None,
        ),
        ("h7_change", "build_report", ["Alpha", 10], None),
        ("h7_may_match", "build_report", ["Beta", 20, "fixed"], None),
    ]
    heldout_specs = [
        ("h_err", "parse_pair", [" Region = eu-west "], None),
        ("h_mut", "mutate_batch", [[" X ", " Y "], {"count": 0}], {"prefix": "h"}),
        ("h_coll", "transform_records", [[{"id": 99, "tag": " Held ", "labels": ["Z"], "rank": 5}]], None),
    ]

    ids = {}
    visible_lines = []
    for name, fn, args, kwargs in visible_specs:
        sid, line = make_scenario(codec, fn, args, kwargs)
        ids[name] = sid
        visible_lines.append(line + "\n")

    heldout_lines = []
    for name, fn, args, kwargs in heldout_specs:
        sid, line = make_scenario(codec, fn, args, kwargs)
        ids[name] = sid
        heldout_lines.append(line + "\n")

    new_sid, new_line = make_scenario(codec, "health_check", [["a", "b"]], None)
    ids["new_req"] = new_sid

    contract = {
        "schema": CONTRACT_SCHEMA,
        "scope": "behaviors",
        "version": 1,
        "compare": {"key_order": True, "messages": True},
        "x-scenarios": [json.loads(new_line)],
        "rules": {
            "err-msg-may-differ": {
                "category": "may-differ",
                "selector": {
                    "scenario": ids["err_msg"],
                    "path": "after-call:$.result.error.message",
                },
            },
            "report-change-version": {
                "category": "must-change",
                "selector": {
                    "scenario": ids["h7_change"],
                    "path": 'after-call:$.result.ok{"version"}',
                },
                "expected": {"result": {"ok": codec.to_value({"version": 2})}},
            },
            "report-change-note": {
                "category": "may-differ",
                "selector": {
                    "scenario": ids["h7_change"],
                    "path": 'after-call:$.result.ok{"note"}',
                },
            },
            "report-change-trace": {
                "category": "out-of-scope",
                "selector": {
                    "scenario": ids["h7_change"],
                    "path": 'after-call:$.result.ok{"trace"}',
                },
            },
            "report-match-version": {
                "category": "must-change",
                "selector": {
                    "scenario": ids["h7_may_match"],
                    "path": 'after-call:$.result.ok{"version"}',
                },
                "expected": {"result": {"ok": codec.to_value({"version": 2})}},
            },
            "report-match-note": {
                "category": "may-differ",
                "selector": {
                    "scenario": ids["h7_may_match"],
                    "path": 'after-call:$.result.ok{"note"}',
                },
            },
            "report-match-trace": {
                "category": "out-of-scope",
                "selector": {
                    "scenario": ids["h7_may_match"],
                    "path": 'after-call:$.result.ok{"trace"}',
                },
            },
            "health-check-new": {
                "category": "new-requirement",
                "selector": {
                    "scenario": new_sid,
                    "path": "after-call:$",
                },
                "expected": {
                    "result": {
                        "ok": codec.to_value({"status": "ready", "count": 2, "dep": "p1b:ok"})
                    },
                    "args_after": codec.to_value([["a", "b"]]),
                    "stdout": {"$bytes": ""},
                    "x-kwargs-after": {"$map": []},
                },
            },
        },
    }
    return {
        HERE / "pools" / "behaviors.jsonl": "".join(visible_lines),
        HERE / "pools" / "behaviors-heldout.jsonl": "".join(heldout_lines),
        HERE / "contract.json": codec.canonical_text(contract) + "\n",
    }


def main():
    codec = load_codec()
    outputs = build_artifacts(codec)
    if "--check" in sys.argv[1:]:
        stale = [p for p, text in outputs.items() if not p.is_file() or p.read_text("utf-8") != text]
        if stale:
            for p in stale:
                print(f"stale: {p}", file=sys.stderr)
            return 1
        return 0
    for path, text in outputs.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
