"""Bind the target module `python/workdays.py` in the target workspace."""

import json
import pathlib
import sys

out = pathlib.Path(json.load(sys.stdin)["session"]["workspace"])
if (out / "python" / "workdays.py").is_file():
    print(json.dumps({"ok": {"artifacts": {"target-module": "python/workdays.py"}}}))
else:
    print(json.dumps({"error": {"code": "missing_artifacts", "message": f"no python/workdays.py in {out}"}}))
