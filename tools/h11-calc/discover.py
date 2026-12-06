"""Discover the calc units; only the `python` target is supported."""

import json
import sys

target = json.load(sys.stdin)["session"]["target"]
if target == "python":
    print(json.dumps({"ok": {"units": ["calc", "calc-heldout"]}}))
else:
    print(json.dumps({"error": {"code": "unsupported-target", "message": f"h11-calc supports python only; got {target!r}"}}))
