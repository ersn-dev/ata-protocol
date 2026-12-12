"""Bind the staged target module and its local dependency in the target workspace."""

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

out = pathlib.Path(session["workspace"])
required = {
    "target": pathlib.Path("python/behaviors.py"),
    "target-dep": pathlib.Path("python/target_dep.py"),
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
