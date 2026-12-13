"""Bind the staged target module `calc/calc.py` in the target workspace."""

import json
import pathlib
import sys

out = pathlib.Path(json.load(sys.stdin)["session"]["workspace"])
if (out / "calc" / "calc.py").is_file():
    print(json.dumps({"ok": {"artifacts": {"target": "calc/calc.py"}}}))
else:
    print(json.dumps({"error": {"code": "missing_artifacts", "message": "stage the target at calc/calc.py"}}))
