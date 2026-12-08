"""Discover P1b behavior units for the `python` target."""

import json
import sys

target = json.load(sys.stdin)["session"]["target"]
if target == "python":
    print(json.dumps({"ok": {"units": ["behaviors", "behaviors-heldout"]}}))
else:
    print(json.dumps({
        "error": {
            "code": "unsupported-target",
            "message": f"p1b-behaviors supports target python only; got {target!r}",
        }
    }))
