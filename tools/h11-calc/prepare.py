"""Bind the staged port module `out/calc/calc.py`."""

import json
import pathlib
import sys

out = pathlib.Path(json.load(sys.stdin)["session"]["out"])
if (out / "calc" / "calc.py").is_file():
    print(json.dumps({"ok": {"artifacts": {"port": "calc/calc.py"}}}))
else:
    print(json.dumps({"error": {"code": "missing-artifacts", "message": "stage the port at calc/calc.py"}}))
