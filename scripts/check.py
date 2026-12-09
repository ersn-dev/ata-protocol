#!/usr/bin/env python3
"""Run the repository checks on any platform: `python scripts/check.py [full|core|cross]`.

full   formatting, lint, the workspace tests, the Python suites, the JavaScript conformance
       check and the spec and conformance indexes (default; what every commit must pass)
core   tests of the platform-independent crates and the JavaScript conformance check
cross  lint for the other operating systems and architectures (`rustup target add` them first)
"""

import json
import os
import pathlib
import posixpath
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORE_CRATES = ["ata-types", "ata-kernel", "ata-compare", "ata-store-fs", "ata-orchestrator"]
CROSS_TARGETS = [
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
]
PYTHON_SUITES = ["drivers/python-function/tests", "drivers/http-sequence/tests", "tools/h12-harness"]


def run(*argv):
    print("+", " ".join(argv), flush=True)
    if subprocess.run(argv, cwd=ROOT).returncode != 0:
        sys.exit(f"check failed: {' '.join(argv)}")


def check_native_target():
    if expected := os.environ.get("ATA_CI_NATIVE_TARGET"):
        info = subprocess.check_output(["rustc", "-vV"], cwd=ROOT, text=True)
        actual = next(line.split()[1] for line in info.splitlines() if line.startswith("host: "))
        if actual != expected:
            sys.exit(f"native checks require {expected}; rustc reports {actual}")


def javascript_conformance():
    tests = sorted((ROOT / "conformance-js").rglob("*.test.mjs"))
    if not tests:
        sys.exit("conformance-js: no tests found")
    run("node", "--test", *(str(path.relative_to(ROOT)) for path in tests))


def spec_index():
    spec = ROOT / "docs" / "spec"
    readme = spec / "README.md"
    if not readme.is_file():
        sys.exit("docs/spec/README.md: missing")
    text = readme.read_text(encoding="utf-8")
    linked = set()
    for raw in re.findall(r"\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)", text):
        if "://" in raw or raw.startswith("#"):
            continue
        target = posixpath.normpath(raw.split("#", 1)[0])
        if target.endswith(".md") and not target.startswith(("/", "..")):
            linked.add(target)
    missing = sorted(t for t in linked if not (spec / t).is_file())
    files = sorted(p.relative_to(spec).as_posix() for p in spec.rglob("*.md") if p.is_file())
    unlisted = [f for f in files if f != "README.md" and f not in linked]
    if missing or unlisted:
        sys.exit(f"docs/spec/README.md: missing {missing}, unlisted {unlisted}")


def conformance_index():
    base = ROOT / "conformance"
    index = json.loads((base / "index.json").read_text(encoding="utf-8"))
    families = [family["path"] for family in index["families"]]

    def listed(path):
        return any(path == f or (f.endswith("/") and path.startswith(f)) for f in families)

    missing = [f for f in families if not (base / f).exists()]
    files = sorted(p.relative_to(base).as_posix() for p in base.rglob("*") if p.is_file())
    unlisted = [f for f in files if f != "index.json" and not listed(f)]
    if missing or unlisted:
        sys.exit(f"conformance/index.json: missing {missing}, unlisted {unlisted}")


def workspace_layering():
    raw = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
        cwd=ROOT,
        text=True,
    )
    packages = {pkg["name"]: pkg for pkg in json.loads(raw)["packages"]}
    allowed_normal = {
        "ata-types": set(),
        "ata-kernel": {"ata-types"},
        "ata-compare": {"ata-types"},
        "ata-store-fs": {"ata-types"},
        "ata-orchestrator": {"ata-types"},
        "ata-engine": {"ata-types"},
        "ata-runtime": {
            "ata-types",
            "ata-kernel",
            "ata-compare",
            "ata-store-fs",
            "ata-orchestrator",
            "ata-engine",
        },
        "ata-cli": {"ata-types", "ata-orchestrator", "ata-runtime"},
        "ata-mcp": {"ata-types", "ata-runtime"},
        "ata-testkit": set(packages) - {"ata-testkit"},
    }
    unclassified = sorted(set(packages) - set(allowed_normal))
    extra = sorted(set(allowed_normal) - set(packages))
    if unclassified or extra:
        sys.exit(f"workspace layering: unclassified={unclassified}, extra={extra}")
    errors = []
    for name, pkg in sorted(packages.items()):
        for dep in pkg["dependencies"]:
            dep_name = dep["name"]
            if dep_name not in packages or dep.get("kind") not in (None, "build"):
                continue
            if dep_name == "ata-testkit":
                errors.append(f"{name} -> {dep_name} (ata-testkit is dev-only)")
            elif dep_name == "ata-store-fs" and name != "ata-runtime":
                errors.append(f"{name} -> {dep_name} (only ata-runtime may depend on ata-store-fs)")
            elif dep_name not in allowed_normal[name]:
                errors.append(f"{name} -> {dep_name} (not in allowed normal dependencies)")
    if errors:
        sys.exit("workspace layering violation(s):\n  " + "\n  ".join(errors))


def _strip_cfg_test_blocks(source):
    out = []
    i = 0
    n = len(source)
    pattern = re.compile(r"#\[cfg\(test\)\]")
    while i < n:
        match = pattern.search(source, i)
        if not match:
            out.append(source[i:])
            break
        out.append(source[i : match.start()])
        j = match.end()
        brace_depth = 0
        saw_open_brace = False
        while j < n:
            ch = source[j]
            if ch == "/" and j + 1 < n and source[j + 1] == "/":
                newline = source.find("\n", j)
                j = n if newline == -1 else newline + 1
                continue
            if ch == "/" and j + 1 < n and source[j + 1] == "*":
                end = source.find("*/", j + 2)
                j = n if end == -1 else end + 2
                continue
            if ch == "r" and j + 1 < n and source[j + 1] in ('"', "#"):
                hashes = 0
                k = j + 1
                while k < n and source[k] == "#":
                    hashes += 1
                    k += 1
                if k < n and source[k] == '"':
                    end_delim = '"' + "#" * hashes
                    end = source.find(end_delim, k + 1)
                    j = n if end == -1 else end + len(end_delim)
                    continue
            if ch == '"':
                j += 1
                while j < n:
                    if source[j] == "\\":
                        j += 2
                    elif source[j] == '"':
                        j += 1
                        break
                    else:
                        j += 1
                continue
            if ch == "{":
                brace_depth += 1
                saw_open_brace = True
            elif ch == "}":
                if saw_open_brace:
                    brace_depth -= 1
                    if brace_depth == 0:
                        j += 1
                        break
            elif not saw_open_brace and ch in (",", ";"):
                j += 1
                break
            j += 1
        i = j
    return "".join(out)


def embedded_schemas():
    canonical = ROOT / "schemas" / "agent-context.schema.json"
    embedded = ROOT / "crates" / "mcp" / "src" / "agent-context.schema.json"
    if not canonical.is_file() or not embedded.is_file():
        sys.exit("embedded_schemas: missing agent-context.schema.json")
    if canonical.read_bytes() != embedded.read_bytes():
        sys.exit(
            "crates/mcp/src/agent-context.schema.json differs from schemas/agent-context.schema.json"
        )
    violations = []
    for crate_dir in sorted((ROOT / "crates").iterdir()):
        src_dir = crate_dir / "src"
        if not src_dir.is_dir():
            continue
        crate_root = crate_dir.resolve()
        for rs_file in sorted(src_dir.rglob("*.rs")):
            rel_parts = rs_file.relative_to(src_dir).parts
            if (
                rs_file.name == "tests.rs"
                or rs_file.name.endswith("_tests.rs")
                or "tests" in rel_parts
            ):
                continue
            non_test = _strip_cfg_test_blocks(rs_file.read_text(encoding="utf-8"))
            if 'include_str!("../../../' in non_test:
                violations.append(f"{rs_file.relative_to(ROOT)}: contains include_str!(\"../../../")
                continue
            for m in re.finditer(r'include_str!\s*\(\s*"([^"]+)"', non_test):
                target = (rs_file.parent / m.group(1)).resolve()
                if not target.is_relative_to(crate_root):
                    violations.append(
                        f"{rs_file.relative_to(ROOT)}: include_str!({m.group(1)!r}) escapes crate root"
                    )
    if violations:
        sys.exit("embedded schema / parent escape violation(s):\n  " + "\n  ".join(violations))


def full():
    workspace_layering()
    embedded_schemas()
    run("cargo", "fmt", "--all", "--check")
    run("cargo", "lint")
    run("cargo", "test", "--workspace", "--locked")
    for suite in PYTHON_SUITES:
        run(sys.executable, "-m", "unittest", "discover", "-s", suite, "-p", "test_*.py")
    javascript_conformance()
    spec_index()
    conformance_index()


def core():
    workspace_layering()
    embedded_schemas()
    run("cargo", "test", "--locked", *(arg for crate in CORE_CRATES for arg in ("-p", crate)))
    javascript_conformance()


def cross():
    for target in CROSS_TARGETS:
        run("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--target", target, "--", "-D", "warnings")


def main():
    checks = {"full": full, "core": core, "cross": cross}
    name = sys.argv[1] if len(sys.argv) > 1 else "full"
    if name not in checks or len(sys.argv) > 2:
        sys.exit(__doc__)
    check_native_target()
    checks[name]()
    print(f"{name}: all checks passed")


if __name__ == "__main__":
    main()
