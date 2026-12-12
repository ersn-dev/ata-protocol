"""Build the staged Go target module into the dispatch binary the Go driver runs."""

import json
import os
from pathlib import Path
import subprocess
import sys


def error(code, message):
    return {"error": {"code": code, "message": message}}


def prepare(session):
    target = session["target"]
    if target != "go":
        return error("unsupported-target", f"textkit-go supports target go only; got {target!r}")

    out = Path(session["workspace"])
    module = out / "go"
    if not (module / "go.mod").is_file():
        return error("missing-artifacts", f"stage the Go target module with go.mod in {module}")

    # -buildvcs=false: VCS stamps would change the bound binary's digest on every commit.
    command = ["go", "-C", str(module), "build", "-trimpath", "-buildvcs=false"]
    tags_file = module / "build-tags"
    try:
        tags = tags_file.read_text(encoding="utf-8").strip() if tags_file.is_file() else ""
    except (OSError, UnicodeError) as exc:
        return error("invalid-artifacts", f"{tags_file}: {exc}")
    if "\n" in tags:
        return error("invalid-artifacts", f"{tags_file} must hold one line of comma-separated build tags")
    if tags:
        command += ["-tags", tags]

    name = "textkit-target.exe" if os.name == "nt" else "textkit-target"
    binary = Path("bin") / name
    try:
        (out / "bin").mkdir(exist_ok=True)
        result = subprocess.run(
            command + ["-o", str(out / binary), "."],
            stdin=subprocess.DEVNULL,
            # The build reads only the staged module, never an enclosing workspace or GOFLAGS.
            env={**os.environ, "GOFLAGS": "", "GOWORK": "off", "GOTOOLCHAIN": "local"},
            capture_output=True,
            text=True,
        )
    except OSError as exc:
        return error("build-failed", f"go build: {exc}")
    if result.returncode != 0:
        return error("build-failed", f"go build exited {result.returncode}: {result.stderr.strip()}")
    return {"ok": {"artifacts": {"target": binary.as_posix()}, "target_artifact": "target"}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"])))
