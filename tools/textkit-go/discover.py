"""Discover the frozen textkit units for this tool's supported target."""

import json
import sys


request = json.load(sys.stdin)
target = request["session"]["target"]
if target == "go":
    reply = {"ok": {"units": ["textkit", "textkit-heldout"]}}
else:
    reply = {"error": {
        "code": "unsupported-target",
        "message": f"textkit-go supports target go only; got {target!r}",
    }}
print(json.dumps(reply))
