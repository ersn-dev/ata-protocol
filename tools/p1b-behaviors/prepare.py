"""Bind the staged port module and local port dependency under `out`."""

import json
import pathlib
import sys

request = json.load(sys.stdin)
session = request["session"]
if session["target"] != "python":
    print(json.dumps({
        "error": {
            "code": "unsupported-target",
            "message": f"p1b-behaviors supports target python only; got {session['target']!r}",
        }
    }))
    sys.exit(0)

out = pathlib.Path(session["out"])
required = {
    "port": pathlib.Path("python/behaviors.py"),
    "port-dep": pathlib.Path("python/port_dep.py"),
}
missing = [rel.as_posix() for rel in required.values() if not (out / rel).is_file()]
if missing:
    print(json.dumps({
        "error": {
            "code": "missing-artifacts",
            "message": f"stage {', '.join(missing)} under {out}",
        }
    }))
else:
    print(json.dumps({"ok": {"artifacts": {k: v.as_posix() for k, v in required.items()}}}))
