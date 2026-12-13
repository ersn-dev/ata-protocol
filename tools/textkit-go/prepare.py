"""Link the tool's Go driver with the staged Go target module into the target driver executable."""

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
        return error("unsupported_target", f"textkit-go supports target go only; got {target!r}")

    out = Path(session["workspace"])
    module = out / "go"
    if not (module / "go.mod").is_file():
        return error("missing_artifacts", f"stage the Go target module with go.mod in {module}")

    # The build links three modules: the tool's `build` (main) and `driver`, both bound files,
    # and the staged target. An explicit go.work names exactly these, never an enclosing one.
    tool = Path.cwd()
    work = out / "bin" / "go.work"
    modules = [tool / "build", tool / "driver", module]
    uses = "".join(f"\t{json.dumps(path.as_posix())}\n" for path in modules)
    # -buildvcs=false: VCS stamps would change the bound binary's digest on every commit.
    command = ["go", "-C", str(tool / "build"), "build", "-trimpath", "-buildvcs=false"]
    tags_file = module / "build-tags"
    try:
        tags = tags_file.read_text(encoding="utf-8").strip() if tags_file.is_file() else ""
    except (OSError, UnicodeError) as exc:
        return error("invalid_artifacts", f"{tags_file}: {exc}")
    if "\n" in tags:
        return error("invalid_artifacts", f"{tags_file} must hold one line of comma-separated build tags")
    if tags:
        command += ["-tags", tags]

    name = "textkit-driver.exe" if os.name == "nt" else "textkit-driver"
    binary = Path("bin") / name
    try:
        work.parent.mkdir(exist_ok=True)
        work.write_text(f"go 1.22\n\nuse (\n{uses})\n", encoding="utf-8")
        result = subprocess.run(
            command + ["-o", str(out / binary), "."],
            stdin=subprocess.DEVNULL,
            # The build reads only these modules, never GOFLAGS or another toolchain.
            env={**os.environ, "GOFLAGS": "", "GOWORK": str(work), "GOTOOLCHAIN": "local"},
            capture_output=True,
            text=True,
        )
    except OSError as exc:
        return error("build_failed", f"go build: {exc}")
    if result.returncode != 0:
        return error("build_failed", f"go build exited {result.returncode}: {result.stderr.strip()}")
    return {"ok": {"artifacts": {"driver": binary.as_posix()}, "target_artifact": "driver"}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"])))
