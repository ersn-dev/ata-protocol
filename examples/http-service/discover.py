"""Discover the drafts unit. The target is any HTTP service on loopback, so every target is accepted."""

import json
import sys

json.load(sys.stdin)
print(json.dumps({"ok": {"units": ["drafts"]}}))
