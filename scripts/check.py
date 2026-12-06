#!/usr/bin/env python3
"""Run the repository checks on any platform: `python scripts/check.py [full|core|cross]`.

full   formatting, lint, the workspace tests, the Python suites, the JavaScript conformance
       check and the ADR and conformance indexes (default; what every commit must pass)
core   tests of the platform-independent crates and the JavaScript conformance check
cross  lint for the other operating systems and architectures (`rustup target add` them first)
"""

import json
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CORE_CRATES = ["ata-types", "ata-kernel", "ata-compare", "ata-store-fs"]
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


def adr_index():
    adr = ROOT / "docs" / "adr"
    readme = (adr / "README.md").read_text(encoding="utf-8").splitlines()
    missing = []
    for path in sorted(adr.glob("[0-9][0-9][0-9]-*.md")):
        lines = path.read_text(encoding="utf-8").splitlines()
        number = path.name[:3]
        title = lines[0].removeprefix(f"# ADR-{number}: ")
        status = next(line.removeprefix("- Status: ") for line in lines if line.startswith("- Status: "))
        row = f"| [{number}]({path.name}) | {title} | {status} |"
        if row not in readme:
            missing.append(row)
    if missing:
        sys.exit("docs/adr/README.md lacks:\n" + "\n".join(missing))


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


def full():
    run("cargo", "fmt", "--all", "--check")
    run("cargo", "lint")
    run("cargo", "test", "--workspace", "--locked")
    for suite in PYTHON_SUITES:
        run(sys.executable, "-m", "unittest", "discover", "-s", suite, "-p", "test_*.py")
    javascript_conformance()
    adr_index()
    conformance_index()


def core():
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
