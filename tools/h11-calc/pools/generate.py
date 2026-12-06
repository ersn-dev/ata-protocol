"""Regenerate the frozen calc pools (one `call` scenario per row, ADR-016 draft-0 bodies)."""

import hashlib
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "drivers" / "python-function" / "codecs"))
from default import canonical_text  # noqa: E402

COMPONENTS = ["result", "args_after", "stdout", "x-kwargs-after"]
VISIBLE = [
    ("parse_amount", ["12.34"]), ("parse_amount", ["-0.5"]), ("parse_amount", ["7"]),
    ("parse_amount", ["1.234"]), ("parse_amount", ["abc"]),
    ("format_amount", [1234]), ("format_amount", [5]), ("format_amount", [0]),
    ("split", [100, 3]), ("split", [7, 0]),
    ("receipt", [[["tea", 250], ["cake", 375]]]),
]
HELDOUT = [
    ("parse_amount", ["0.07"]), ("parse_amount", ["-3.1"]), ("format_amount", [-1205]),
    ("format_amount", [100000]), ("split", [-10, 4]), ("receipt", [[["refund", -499]]]),
]


def row(fn, args):
    body = {"steps": [{"action": "call", "input": {"$map": [["fn", fn], ["args", args]]}}],
            "points": {"after-call": {"after_step": 0, "components": COMPONENTS}}}
    digest = hashlib.sha256(canonical_text(body).encode()).hexdigest()
    return canonical_text({"scenario_id": f"sha256:{digest}", "body": body})


for name, calls in [("calc", VISIBLE), ("calc-heldout", HELDOUT)]:
    (HERE / f"{name}.jsonl").write_text("".join(row(fn, args) + "\n" for fn, args in calls))
