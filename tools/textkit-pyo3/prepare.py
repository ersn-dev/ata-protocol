"""Bind the staged PyO3 package and refuse ambiguous native modules."""

from importlib.machinery import EXTENSION_SUFFIXES
import json
from pathlib import Path
import sys


def error(code, message):
    return {"error": {"code": code, "message": message}}


def package_files(directory, ancestors=frozenset()):
    resolved = directory.resolve(strict=True)
    if resolved in ancestors:
        raise ValueError(f"package directory symlink cycle at {directory}")
    ancestors = ancestors | {resolved}
    for path in sorted(directory.iterdir()):
        if path.name == "__pycache__" and path.is_dir():
            continue
        if path.is_dir():
            yield from package_files(path, ancestors)
        elif path.is_file():
            yield path


def prepare(session):
    target = session["target"]
    if target != "rust-pyo3":
        return error("unsupported-target", f"textkit-pyo3 supports target rust-pyo3 only; got {target!r}")

    out = Path(session["workspace"])
    package = out / "python" / "textkit_rs"
    wrapper = package / "__init__.py"
    candidates = [package / f"_native{suffix}" for suffix in EXTENSION_SUFFIXES]
    native = [path for path in candidates if path.is_file()]
    if len(native) > 1:
        matches = ", ".join(path.name for path in native)
        return error("ambiguous-native", f"multiple importable textkit_rs._native extensions: {matches}")
    if not wrapper.is_file() or not native:
        return error("missing-artifacts", f"stage textkit_rs with __init__.py and one _native extension in {package}")

    try:
        artifacts = {}
        for path in package_files(package):
            relative = path.relative_to(out).as_posix()
            if path == wrapper:
                binding = "target-wrapper"
            elif path == native[0]:
                binding = "target-native"
            else:
                binding = "package-" + path.relative_to(package).as_posix().encode("utf-8").hex()
            artifacts[binding] = relative
    except (OSError, ValueError) as exc:
        return error("invalid-artifacts", str(exc))
    return {"ok": {"artifacts": artifacts}}


request = json.load(sys.stdin)
print(json.dumps(prepare(request["session"])))
