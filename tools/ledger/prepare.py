"""Bind the target module `python/ledger.py` in the target workspace."""

import json
import pathlib
import sys

out = pathlib.Path(json.load(sys.stdin)["session"]["workspace"])
if (out / "python" / "ledger.py").is_file():
    print(json.dumps({"ok": {"artifacts": {"target-module": "python/ledger.py"}}}))
else:
    print(json.dumps({"error": {"code": "missing-artifacts", "message": f"no python/ledger.py in {out}"}}))
