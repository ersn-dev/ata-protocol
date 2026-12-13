"""Replay an imported corpus through the Python function driver and compare with the recording.

    run_equivalence.py CORPUS_DIR [--timeout SECONDS]

CORPUS_DIR is written by import_rust_anything.py. The harness starts `driver.py` once (side
`original`, slots `module` / `import_root` from corpus.json, `value_codec` naming the bound
codecs/rust_anything.py), sends every scenario of scenarios.jsonl in one `execute`, and compares
each row of expected.jsonl with the observation returned for its scenario id: `result` (ok values
by canonical ADR-015 text, errors by `kind` and `native`), `args_after`, `x-kwargs-after` and `stdout`.
Expected observations never reach the driver. Exit status 0 only if every row matches.
"""

import argparse
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import import_rust_anything as ira  # noqa: E402

DRIVER_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DRIVER = os.path.join(DRIVER_ROOT, "driver.py")
CODEC = os.path.join(DRIVER_ROOT, "codecs", "rust_anything.py")
BINDINGS = {
    "files": {
        "python-function": DRIVER,
        "default-codec": os.path.join(DRIVER_ROOT, "codecs", "default.py"),
        "rust-anything-codec": CODEC,
    },
    "lock_files": {},
    "artifacts": {},
}
COMPARED = ("args_after", "x-kwargs-after", "stdout")


class DriverError(Exception):
    """The driver session failed (transport, RPC error, protocol violation)."""


def read_jsonl(path):
    with open(path, encoding="utf-8") as f:
        return [ira.loads(line) for line in f if line.strip()]


class Driver:
    """One driver process speaking JSON-RPC 2.0 over NDJSON, one request in flight."""

    def __init__(self, timeout):
        self.timeout = timeout
        self.stderr = tempfile.TemporaryFile()
        env = dict(os.environ, PYTHONHASHSEED="0", PYTHONDONTWRITEBYTECODE="1")
        self.proc = subprocess.Popen(
            [sys.executable, DRIVER],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr,
            env=env,
            cwd=DRIVER_ROOT,
        )
        self.lines = queue.Queue()
        self.pump = threading.Thread(target=self._pump, daemon=True)
        self.pump.start()
        self.next_id = 0
        self.calls = {}

    def _pump(self):
        for line in self.proc.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def call(self, method, params):
        self.next_id += 1
        self.calls[method] = self.calls.get(method, 0) + 1
        request = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}
        try:
            self.proc.stdin.write(ira.canonical_bytes(request) + b"\n")
            self.proc.stdin.flush()
        except BrokenPipeError as e:
            raise DriverError(f"{method}: driver closed stdin") from e
        try:
            line = self.lines.get(timeout=self.timeout)
        except queue.Empty as e:
            raise DriverError(f"{method}: no reply within {self.timeout}s") from e
        if line is None:
            raise DriverError(f"{method}: driver exited (status {self.proc.poll()})")
        try:
            reply = ira.loads(line.decode("utf-8"))
        except ValueError as e:
            raise DriverError(f"{method}: malformed reply: {e}") from e
        if not isinstance(reply, dict) or reply.get("jsonrpc") != "2.0" or reply.get("id") != self.next_id:
            raise DriverError(f"{method}: reply is not a JSON-RPC response to id {self.next_id}")
        if "error" in reply:
            raise DriverError(f"{method}: RPC error {json.dumps(reply['error'], ensure_ascii=False)}")
        if "result" not in reply:
            raise DriverError(f"{method}: reply without result")
        return reply["result"]

    def close(self):
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.pump.join(timeout=10)
        self.proc.stdout.close()

    def stderr_tail(self, limit=4000):
        self.stderr.seek(0)
        return self.stderr.read().decode("utf-8", "replace")[-limit:]


def compare(expected, actual):
    """Differences between an expected and an actual observation, as (component, detail) pairs."""
    diffs = []
    if set(actual) != set(expected):
        diffs.append(("components", f"expected {sorted(expected)}, got {sorted(actual)}"))
    if "result" in expected and "result" in actual:
        diffs.extend(_compare_result(expected["result"], actual["result"]))
    for name in COMPARED:
        if name in expected and name in actual:
            want = ira.canonical(ira.canonical_value(expected[name]))
            try:
                got = ira.canonical(ira.canonical_value(actual[name]))
            except (ValueError, TypeError) as e:
                diffs.append((name, f"invalid ADR-015 value ({e}): {ira.canonical(actual[name])}"))
                continue
            if want != got:
                diffs.append((name, f"expected {want}, got {got}"))
    return diffs


def _compare_result(want, got):
    if not isinstance(got, dict) or len(got) != 1 or not ({"ok", "error"} & set(got)):
        return [("result", f"malformed result {ira.canonical(got)}")]
    if "error" in want:
        if "error" not in got:
            return [("result", f"expected error {want['error']['kind']} ({want['error'].get('native')}), "
                               f"got ok {ira.canonical(got['ok'])}")]
        if not isinstance(got["error"], dict):
            return [("result", f"malformed error {ira.canonical(got)}")]
        kind = got["error"].get("kind")
        native = got["error"].get("native")
        want_native = want["error"].get("native")
        if kind != want["error"]["kind"] or native != want_native:
            return [("result", f"expected error {want['error']['kind']} ({want_native}), "
                               f"got {ira.canonical(got['error'])}")]
        return []
    if "ok" not in got:
        return [("result", f"expected ok {ira.canonical(want['ok'])}, got error {ira.canonical(got['error'])}")]
    w = ira.canonical(ira.canonical_value(want["ok"]))
    try:
        g = ira.canonical(ira.canonical_value(got["ok"]))
    except (ValueError, TypeError) as e:
        return [("result", f"invalid ADR-015 value ({e}): {ira.canonical(got['ok'])}")]
    return [] if w == g else [("result", f"expected ok {w}, got ok {g}")]


def run(corpus_dir, timeout=600.0):
    """Replay `corpus_dir` and return a report dict (see `format_report`)."""
    corpus_dir = os.path.abspath(corpus_dir)
    with open(os.path.join(corpus_dir, "corpus.json"), encoding="utf-8") as f:
        corpus = ira.loads(f.read())
    scenarios = read_jsonl(os.path.join(corpus_dir, "scenarios.jsonl"))
    expected = read_jsonl(os.path.join(corpus_dir, "expected.jsonl"))
    for s in scenarios:
        if ira.scenario_id(s["body"]) != s["scenario_id"]:
            raise ValueError(f"scenario id does not match its body: {s['scenario_id']}")
    declared = {s["scenario_id"]: s["body"]["points"] for s in scenarios}
    slots = {
        "module": corpus["slots"]["module"],
        "import_root": os.path.relpath(os.path.join(corpus_dir, corpus["slots"]["import_root"]), DRIVER_ROOT),
        "value_codec": "rust-anything-codec",
    }
    report = {
        "corpus": corpus_dir,
        "source": corpus["source"],
        "rows": len(expected),
        "scenarios": len(scenarios),
        "unsupported": corpus.get("unsupported", []),
        "effect_rows": corpus["effect_rows"],
        "protocol": [],
        "mismatches": [],
        "failures": [],
        "missing": [],
        "matched": 0,
    }
    driver = Driver(timeout)
    report["pid"] = driver.proc.pid
    executed = None
    try:
        init = driver.call(
            "initialize",
            {
                "protocols": ["ata-driver-batch/0"],
                "side": "original",
                "root": DRIVER_ROOT,
                "slots": slots,
                "bindings": BINDINGS,
            },
        )
        report["initialize"] = init
        if init.get("x-pid") != driver.proc.pid:
            report["protocol"].append(f"x-pid {init.get('x-pid')} is not the spawned pid {driver.proc.pid}")
        inputs = [{"scenario_id": s["scenario_id"], "body": s["body"]} for s in scenarios]
        executed = driver.call("execute", {"scenarios": inputs})
        if driver.call("shutdown", {}) is not None:
            report["protocol"].append("shutdown result is not null")
    except DriverError as e:
        report["protocol"].append(f"driver session failed: {e}")
        report["stderr"] = driver.stderr_tail()
    finally:
        driver.close()
        driver.stderr.close()
        report["execute_calls"] = driver.calls.get("execute", 0)
        report["exit_status"] = driver.proc.returncode
    if report["exit_status"] != 0:
        report["protocol"].append(f"driver exit status {report['exit_status']}")
    if executed is None:
        report["missing"] = [_link(e) for e in expected]
        return report

    observed, order = {}, []
    for record in executed.get("observations", []):
        sid, point = record.get("scenario_id"), record.get("point")
        if sid not in declared or point not in declared[sid]:
            report["protocol"].append(f"unknown observation {sid} {point}")
            continue
        if (sid, point) in observed:
            report["protocol"].append(f"repeated observation {sid} {point}")
            continue
        if record.get("schema") != ira.SCHEMA:
            report["protocol"].append(f"observation {sid} has schema {record.get('schema')!r}")
        components = declared[sid][point]["components"]
        if set(record.get("observation", {})) != set(components):
            report["protocol"].append(
                f"observation {sid} components {sorted(record.get('observation', {}))}, declared {components}"
            )
        observed[(sid, point)] = record["observation"]
        order.append(sid)
    position = {s["scenario_id"]: i for i, s in enumerate(scenarios)}
    if [position[s] for s in order] != sorted(position[s] for s in order):
        report["protocol"].append("observations are not in request order")
    failed = {}
    for failure in executed.get("failures", []):
        sid = failure.get("scenario_id")
        if sid not in declared:
            report["protocol"].append(f"failure for unknown scenario {sid}")
        elif sid in failed or any(k[0] == sid for k in observed):
            report["protocol"].append(f"failure for {sid} repeated or alongside observations")
        failed[sid] = failure.get("reason")

    for row in expected:
        sid, link = row["scenario_id"], _link(row)
        actual = observed.get((sid, row["point"]))
        if sid in failed and actual is None:
            report["failures"].append(dict(link, reason=failed[sid]))
        elif actual is None:
            report["missing"].append(link)
        else:
            diffs = compare(row["observation"], actual)
            if diffs:
                report["mismatches"].append(dict(link, diffs=diffs))
            else:
                report["matched"] += 1
    return report


def _link(row):
    origin = row.get("x-rust-anything-origin", {})
    return {"line": origin.get("line"), "file": origin.get("file"), "scenario_id": row["scenario_id"]}


def differs(report):
    return bool(
        report["protocol"] or report["mismatches"] or report["failures"] or report["missing"] or report["unsupported"]
    )


def format_report(report):
    out = [
        f"corpus {report['corpus']}",
        f"source {report['source']['label']} {report['source']['file']}",
        f"driver pid {report.get('pid')} (x-pid {report.get('initialize', {}).get('x-pid')}), "
        f"execute calls {report.get('execute_calls', 0)}, exit status {report.get('exit_status')}",
    ]
    for problem in report["protocol"]:
        out.append(f"PROTOCOL {problem}")
    for u in report["unsupported"]:
        out.append(f"UNSUPPORTED line {u['line']}: {u['reason']}")
    for m in report["mismatches"]:
        for component, detail in m["diffs"]:
            out.append(f"MISMATCH line {m['line']} {m['scenario_id']} {component}: {detail}")
    for f in report["failures"]:
        out.append(f"FAILURE line {f['line']} {f['scenario_id']}: {f['reason']}")
    for m in report["missing"]:
        out.append(f"MISSING line {m['line']} {m['scenario_id']}")
    if report.get("stderr"):
        out.append("driver stderr (tail):\n" + report["stderr"])
    out.append(
        f"rows {report['rows']} (scenarios {report['scenarios']}): matched {report['matched']}, "
        f"mismatched {len(report['mismatches'])}, failed {len(report['failures'])}, "
        f"missing {len(report['missing'])}, unsupported {len(report['unsupported'])}, "
        f"protocol problems {len(report['protocol'])}"
    )
    out.append(
        f"effect evidence: rust-anything recorded args_after/kwargs_after/stdout in "
        f"{report['effect_rows']} of {report['rows']} rows; the other rows' effect expectations are "
        f"reconstructed from their inputs (import profile rule 3) and show only round-trip/no-mutation"
    )
    return "\n".join(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("corpus_dir")
    parser.add_argument("--timeout", type=float, default=600.0)
    a = parser.parse_args(argv)
    report = run(a.corpus_dir, a.timeout)
    print(format_report(report))
    return 1 if differs(report) else 0


if __name__ == "__main__":
    sys.exit(main())
