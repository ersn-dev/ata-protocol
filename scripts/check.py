#!/usr/bin/env python3
"""Run the repository checks on any platform: `python scripts/check.py [full|core|cross]`.

full   formatting, lint, the workspace tests, the Python suites, the Go modules, the JavaScript
       conformance check and the spec and conformance indexes (default; what every commit must pass)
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
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORE_CRATES = ["ata-types", "ata-kernel"]
# Platform-sensitive tests inside full-only crates, run by `core` as (package, target args, filters).
CORE_FILTERED = [
    (
        "ata-host",
        ["--lib", "--test", "contract"],
        ["store::", "prerequisite::", "process::", "folder::", "working_copy::"],
    ),
    ("ata-runtime", ["--lib"], ["diff::"]),
]
CROSS_TARGETS = [
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
]
PYTHON_SUITES = ["drivers/python-function/tests", "tools/codec-isolation-tests"]
GO_MODULES = ["tools/textkit-go/driver", "crates/testkit/fixtures/textkit-go-target"]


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


def go_modules():
    for module in GO_MODULES:
        print(f"+ gofmt -l {module}", flush=True)
        unformatted = subprocess.check_output(["gofmt", "-l", "."], cwd=ROOT / module, text=True)
        if unformatted.strip():
            sys.exit(f"check failed: gofmt {module}: {unformatted.split()}")
        run("go", "-C", module, "vet", "./...")
        run("go", "-C", module, "test", "./...")

    build_module = "tools/textkit-go/build"
    print(f"+ gofmt -l {build_module}", flush=True)
    unformatted = subprocess.check_output(["gofmt", "-l", "."], cwd=ROOT / build_module, text=True)
    if unformatted.strip():
        sys.exit(f"check failed: gofmt {build_module}: {unformatted.split()}")
    with tempfile.TemporaryDirectory() as tmp:
        work = pathlib.Path(tmp) / "go.work"
        uses = "".join(
            f"\t{json.dumps((ROOT / module).as_posix())}\n"
            for module in [build_module, *GO_MODULES]
        )
        work.write_text(f"go 1.22\n\nuse (\n{uses})\n", encoding="utf-8")
        argv = ("go", "-C", build_module, "vet", "./...")
        print("+", " ".join(argv), flush=True)
        env = {**os.environ, "GOWORK": str(work), "GOTOOLCHAIN": "local", "GOFLAGS": ""}
        if subprocess.run(argv, cwd=ROOT, env=env).returncode != 0:
            sys.exit(f"check failed: {' '.join(argv)}")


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
        "ata-host": {"ata-types"},
        "ata-drivers": {"ata-types", "ata-host"},
        "ata-runtime": {
            "ata-types",
            "ata-kernel",
            "ata-host",
        },
        "ata-cli": {"ata-types", "ata-host", "ata-drivers", "ata-runtime"},
        "ata-mcp": {"ata-types", "ata-runtime"},
        "ata-e2e": set(),
        "ata-testkit": {"ata-types"},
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
            elif dep_name not in allowed_normal[name]:
                errors.append(f"{name} -> {dep_name} (not in allowed normal dependencies)")
    if errors:
        sys.exit("workspace layering violation(s):\n  " + "\n  ".join(errors))


def full():
    workspace_layering()
    run("cargo", "fmt", "--all", "--check")
    run("cargo", "lint")
    run("cargo", "test", "--workspace", "--locked")
    for suite in PYTHON_SUITES:
        run(sys.executable, "-m", "unittest", "discover", "-s", suite, "-p", "test_*.py")
    go_modules()
    javascript_conformance()
    spec_index()
    conformance_index()


def core():
    workspace_layering()
    run("cargo", "test", "--locked", *(arg for crate in CORE_CRATES for arg in ("-p", crate)))
    for package, targets, filters in CORE_FILTERED:
        run("cargo", "test", "--locked", "-p", package, *targets, "--", *filters)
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
