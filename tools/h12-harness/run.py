"""H12: two tools share the Python function driver with different codecs (P2a prototype).

Runs `h12-ledger` and `h12-calendar` through the real `ata` CLI, each in its own temporary
repository: first one after the other, then both at once. For every session it checks

- driver-side codec evidence (stderr lines the codecs write): every driver process of the
  session loaded only its own tool's codec file plus `default.py`, opened no other codec file
  afterwards, and ran under its own manifest's `H12_TOOL`;
- the session's evidence store (`.ata/`) names none of the other tool's identifiers;
- sequential and concurrent runs produce byte-identical baselines and the same revisions;
- the port matches and passes the gate; planted wrong ports are caught by plain comparison of
  the custom types; the tolerant type's rounding-boundary unit (`ledger-boundary`) mismatches.

Usage: `python3 tools/h12-harness/run.py [path/to/ata]` (default `$CARGO_TARGET_DIR/debug/ata`,
else `target/debug/ata`). Exits 1 if any check fails. Prints a JSON summary.
"""

import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading

WORKTREE = pathlib.Path(__file__).resolve().parents[2]
TOOLS = WORKTREE / "tools"
TOOL_IDS = {
    "h12-ledger": {"module": "ledger", "codec": "h12_ledger.py", "key": "ledger-codec",
                   "tag": "$x-h12-ledger-", "units": ["ledger", "ledger-boundary"]},
    "h12-calendar": {"module": "workdays", "codec": "h12_calendar.py", "key": "calendar-codec",
                     "tag": "$x-h12-calendar-", "units": ["calendar"]},
}
# Wrong ports: (tool, label, old text, new text, caught?) applied to the port module. The pound
# factor is unreachable: the codec stores quantities in SI base units, so a decoded input is
# always in kg and the port's `lb` branch never runs (notes/p2a-h12.md).
MUTANTS = [
    ("h12-ledger", "split-remainder-last", "share + (i < rest)", "share + (i >= parts - rest)", True),
    ("h12-ledger", "pound-factor", '"lb": 453.59237', '"lb": 453.6', False),
    ("h12-calendar", "month-end-friday-off-by-one", "last.weekday() - 4", "last.weekday() - 3", True),
]
failures = []


def check(ok, message):
    if not ok:
        failures.append(message)
    return ok


def ata_binary():
    if len(sys.argv) > 1:
        return pathlib.Path(sys.argv[1]).resolve()
    target = os.environ.get("CARGO_TARGET_DIR")
    return (pathlib.Path(target) if target else WORKTREE / "target") / "debug" / "ata"


class Session:
    def __init__(self, ata, tool, base, port_edit=None):
        self.ata, self.tool, self.ids = ata, tool, TOOL_IDS[tool]
        self.repo = base / tool / "repo"
        self.env = dict(os.environ, ATA_PLUGIN_PATH=str(TOOLS), XDG_DATA_HOME=str(base / tool / "data"))
        project = TOOLS / tool / "project"
        module = self.ids["module"] + ".py"
        (self.repo / "src").mkdir(parents=True)
        (self.repo / "out" / "python").mkdir(parents=True)
        shutil.copy(project / "src" / module, self.repo / "src" / module)
        port = (project / "port" / module).read_text()
        if port_edit:
            old, new = port_edit
            check(port.count(old) == 1, f"{tool}: mutant anchor {old!r} not unique")
            port = port.replace(old, new)
        (self.repo / "out" / "python" / module).write_text(port)
        self.stderr = []
        self.outputs = {}

    def ata_cmd(self, *args):
        proc = subprocess.run([str(self.ata), "--repo", str(self.repo), *args], env=self.env,
                              capture_output=True, text=True, timeout=300)
        self.stderr.append(proc.stderr)
        self.outputs[" ".join(args)] = proc.stdout
        return proc

    def run(self, gate_units):
        for args in (("init", "--source", f"{self.tool}:original", "--target", f"{self.tool}:python",
                      "--out", "out"), ("discover",), ("record",)):
            proc = self.ata_cmd(*args)
            check(proc.returncode == 0, f"{self.tool}: ata {args[0]} failed: {proc.stderr[-500:]}")
        self.verify = {}
        for unit in self.ids["units"]:
            proc = self.ata_cmd("--json", "verify", unit)
            # The JSON report is printed whether or not the cases match.
            self.verify[unit] = json.loads(proc.stdout) if proc.stdout.startswith("{") else None
        self.gate = {unit: self.ata_cmd("gate", unit) for unit in gate_units}
        return self

    def statuses(self, unit):
        report = self.verify.get(unit)
        return [case["status"] for case in report["report"]["cases"]] if report else None

    def codec_lines(self):
        lines = []
        for text in self.stderr:
            for line in text.splitlines():
                if line.startswith("{") and '"x-h12-codec"' in line:
                    lines.append(json.loads(line))
        return lines

    def evidence(self):
        """Every byte the session's store holds, keyed by relative path."""
        store = self.repo / ".ata"
        return {p.relative_to(store).as_posix(): p.read_bytes() for p in sorted(store.rglob("*")) if p.is_file()}


def check_scope(session, other):
    """Driver-side: own codec only; store: none of the other tool's identifiers."""
    own, foreign = TOOL_IDS[session.tool], TOOL_IDS[other]
    lines = session.codec_lines()
    loads = [line for line in lines if line["event"] == "load"]
    exits = [line for line in lines if line["event"] == "exit"]
    check(loads and len(loads) == len(exits), f"{session.tool}: codec load/exit lines {len(loads)}/{len(exits)}")
    for line in lines:
        check(line["tool"] == session.tool, f"{session.tool}: driver ran with H12_TOOL={line['tool']}")
        check(pathlib.Path(line["file"]).name == own["codec"], f"{session.tool}: loaded {line['file']}")
        check(line.get("codec_modules", ["default.py", own["codec"]]) == sorted(["default.py", own["codec"]]),
              f"{session.tool}: codec modules {line.get('codec_modules')}")
        check(not line.get("opened_after_load"), f"{session.tool}: opened {line.get('opened_after_load')}")
    blob = b"\n".join(session.evidence().values())
    needles = [other, foreign["codec"].removesuffix(".py"), foreign["key"], foreign["tag"], foreign["module"]]
    leaked = [n for n in needles if re.search(re.escape(n).encode(), blob)]
    check(not leaked, f"{session.tool}: evidence names {leaked}")
    tags = sorted(set(re.findall(rb'\$x-h12-[a-z]+-[a-z]+', blob)))
    return {"driver_pids": sorted({line["pid"] for line in loads}),
            "codec_modules": loads[0]["codec_modules"] if loads else None,
            "opened_after_load": sorted({n for line in exits for n in line["opened_after_load"]}),
            "own_tags_in_evidence": [t.decode() for t in tags],
            "foreign_identifiers_in_evidence": leaked}


def main():
    ata = ata_binary()
    check(ata.is_file(), f"no ata binary at {ata}")
    summary = {}
    with tempfile.TemporaryDirectory(prefix="ata-h12-") as temp:
        temp = pathlib.Path(temp)
        gate = {"h12-ledger": ["ledger"], "h12-calendar": ["calendar"]}

        sequential = {t: Session(ata, t, temp / "seq").run(gate[t]) for t in TOOL_IDS}
        concurrent = {t: Session(ata, t, temp / "con") for t in TOOL_IDS}
        threads = [threading.Thread(target=s.run, args=(gate[t],)) for t, s in concurrent.items()]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        lifetimes = {}
        for tool, session in concurrent.items():
            spans = {}
            for line in session.codec_lines():
                spans.setdefault(line["pid"], []).append(line["time"])
            lifetimes[tool] = [(min(t), max(t)) for t in spans.values()]
        ledger, calendar = lifetimes["h12-ledger"], lifetimes["h12-calendar"]
        overlapping = sum(1 for a in ledger for b in calendar if a[0] < b[1] and b[0] < a[1])
        # Driver processes of the two tools alive at the same time (codec load..exit windows).
        summary["concurrent_overlapping_driver_pairs"] = overlapping
        check(overlapping > 0, "no two drivers of different tools were alive at the same time")

        for mode, sessions in (("sequential", sequential), ("concurrent", concurrent)):
            report = {}
            for tool, session in sessions.items():
                other = next(t for t in TOOL_IDS if t != tool)
                entry = check_scope(session, other)
                main_unit = gate[tool][0]
                entry["statuses"] = {u: session.statuses(u) for u in TOOL_IDS[tool]["units"]}
                check(entry["statuses"][main_unit] and set(entry["statuses"][main_unit]) == {"match"},
                      f"{mode} {tool}: {main_unit} statuses {entry['statuses'][main_unit]}")
                entry["gate"] = {u: p.stdout.strip() for u, p in session.gate.items()}
                check(all(p.returncode == 0 for p in session.gate.values()), f"{mode} {tool}: gate failed")
                report[tool] = entry
            summary[mode] = report
        concurrent_pids = [set(summary["concurrent"][t]["driver_pids"]) for t in TOOL_IDS]
        check(not concurrent_pids[0] & concurrent_pids[1], "concurrent sessions shared a driver process")

        summary["same_evidence_sequential_and_concurrent"] = {}
        for tool in TOOL_IDS:
            seq, con = sequential[tool].evidence(), concurrent[tool].evidence()
            objects = lambda e: {k: v for k, v in e.items() if k.startswith("objects/")}  # noqa: E731
            same = objects(seq) == objects(con)
            summary["same_evidence_sequential_and_concurrent"][tool] = same
            check(same, f"{tool}: evidence objects differ between sequential and concurrent runs")

        boundary = sequential["h12-ledger"].verify["ledger-boundary"]
        summary["ledger_boundary"] = boundary and boundary["report"]["cases"]
        check(sequential["h12-ledger"].statuses("ledger-boundary") == ["mismatch"],
              "ledger-boundary did not mismatch")

        summary["mutants"] = {}
        for tool, label, old, new, expected in MUTANTS:
            session = Session(ata, tool, temp / "mut" / label, (old, new)).run(gate[tool])
            statuses = session.statuses(gate[tool][0])
            caught = bool(statuses) and "mismatch" in statuses and session.gate[gate[tool][0]].returncode != 0
            summary["mutants"][label] = {"tool": tool, "mismatches": statuses and statuses.count("mismatch"),
                                         "caught": caught, "expected_caught": expected}
            check(caught == expected, f"mutant {label}: caught={caught}, expected {expected}: {statuses}")
    summary["failures"] = failures
    print(json.dumps(summary, indent=2))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
