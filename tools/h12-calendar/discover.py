"""Discover this tool's units for target `python`."""

import json
import sys

target = json.load(sys.stdin)["session"]["target"]
if target == "python":
    print(json.dumps({"ok": {"units": ["calendar"]}}))
else:
    print(json.dumps({"error": {"code": "unsupported-target", "message": f"h12-calendar supports target python only; got {target!r}"}}))
