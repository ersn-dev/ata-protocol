"""Bind the staged target service: `drafts-target/app.py` plus its sibling Python files in the target workspace."""

import json
from pathlib import Path
import sys

PACKAGE = "drafts-target"
ENTRY = "app.py"


def error(code, message):
    return {"error": {"code": code, "message": message}}


def prepare(session, unit):
    if unit != "drafts":
        return error("unknown-unit", f"http-service has unit drafts only; got {unit!r}")
    out = Path(session["workspace"])
    directory = out / PACKAGE
    if not (directory / ENTRY).is_file():
        return error("missing-artifacts", f"stage the target service as {directory / ENTRY}")
    artifacts = {}
    for path in sorted(directory.glob("*.py")):
        if not path.is_file():
            continue
        stem = path.stem.replace("_", "-").lower()
        artifacts["target-app" if path.name == ENTRY else f"target-module-{stem}"] = path.relative_to(out).as_posix()
    return {"ok": {"artifacts": artifacts}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"], request.get("unit"))))
