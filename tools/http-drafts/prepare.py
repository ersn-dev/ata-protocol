"""Bind the staged port service: `drafts-port/app.py` plus its sibling Python files under `out`."""

import json
from pathlib import Path
import sys

PACKAGE = "drafts-port"
ENTRY = "app.py"


def error(code, message):
    return {"error": {"code": code, "message": message}}


def prepare(session, unit):
    if unit != "drafts":
        return error("unknown-unit", f"http-drafts has unit drafts only; got {unit!r}")
    out = Path(session["out"])
    directory = out / PACKAGE
    if not (directory / ENTRY).is_file():
        return error("missing-artifacts", f"stage the port service as {directory / ENTRY}")
    artifacts = {}
    for path in sorted(directory.glob("*.py")):
        if not path.is_file():
            continue
        stem = path.stem.replace("_", "-").lower()
        artifacts["port-app" if path.name == ENTRY else f"port-module-{stem}"] = path.relative_to(out).as_posix()
    return {"ok": {"artifacts": artifacts}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"], request.get("unit"))))
