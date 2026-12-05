"""Discover the frozen textkit units for this tool's supported target."""

import json
import sys


request = json.load(sys.stdin)
target = request["session"]["target"]
if target == "rust-pyo3":
    reply = {"ok": {"units": ["textkit", "textkit-heldout"]}}
else:
    reply = {"error": {
        "code": "unsupported-target",
        "message": f"textkit-pyo3 supports target rust-pyo3 only; got {target!r}",
    }}
print(json.dumps(reply))
