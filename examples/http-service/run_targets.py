"""Run the original drafts service and each frozen target through the http-sequence driver.

    python3 examples/http-service/run_targets.py [k p1 ...]

A tool-side smoke check, not the checker: this script drives the scenario pool step by step
over `ata-driver-sequence/0` (as the runner does), runs the original twice to show its
observations reproduce, and applies `contract.json` in the narrow form this tool needs
(`must-change` at one status, `excluded` headers) to list each target's differences. It exits
1 when a target's differences are not the frozen ones from the preregistered expectations. The kernel's verdict
comes from the real pipeline.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, HERE)

import make_pool  # noqa: E402
import stage  # noqa: E402

MANIFEST = json.load(open(os.path.join(HERE, "ata-tool.json"), encoding="utf-8"))
CONTRACT = json.load(open(os.path.join(HERE, "contract.json"), encoding="utf-8"))
NAMES = {make_pool.scenario_id(body): name for name, body in make_pool.SCENARIOS.items()}
MAIN = make_pool.MAIN
ALL_POINTS = [(name, point) for name, body in make_pool.SCENARIOS.items() for point in body["points"]]

# Frozen expectations: (scenario, point, field) differences, plus scenarios that fail.
EXPECTED = {
    "k": (set(), set()),
    "p1": ({(MAIN, "publish-rejected", "status")}, set()),
    "p2": ({(MAIN, "publish-rejected", "body")}, set()),
    "p3": ({(s, p, "header:content-type") for s, p in ALL_POINTS}, set()),
    "p4": ({(MAIN, "still-draft", "body")}, set()),
    "p5": (set(), set()),
    "p6": (set(), {MAIN}),
}


def driver_entry(side):
    """The manifest's driver entry for the `original` side (source) or the `target` side."""
    if side == "original":
        return next(iter(MANIFEST["sources"].values()))["driver"]
    return next(iter(MANIFEST["targets"].values()))["driver"]


def resolve_ata_bin():
    if env_bin := os.environ.get("ATA_BIN"):
        return env_bin
    exe = "ata.exe" if os.name == "nt" else "ata"
    for profile in ("debug", "release"):
        candidate = os.path.join(REPO_ROOT, "target", profile, exe)
        if os.path.isfile(candidate):
            return candidate
    return shutil.which("ata") or "ata"


class DriverClient:
    """A minimal runner side of `ata-driver-sequence/0`."""

    def __init__(self, side, root, slots):
        env = {**os.environ, **driver_entry(side).get("env", {})}
        self.process = subprocess.Popen(
            [resolve_ata_bin(), "driver", "http-sequence"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env=env,
        )
        self.next_id = 0
        bindings = {"files": {}, "lock_files": {}, "artifacts": {}}
        reply = self.call("initialize", {
            "protocols": ["ata-driver-sequence/0"], "side": side, "root": root, "slots": slots, "bindings": bindings,
        })
        if reply.get("execution") != "sequence":
            raise RuntimeError(f"unexpected initialize reply {reply}")

    def call(self, method, params):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}
        self.process.stdin.write(json.dumps(message).encode("utf-8") + b"\n")
        self.process.stdin.flush()
        reply = json.loads(self.process.stdout.readline())
        if reply.get("id") != self.next_id or "error" in reply:
            raise RuntimeError(f"{method} failed: {reply}")
        return reply["result"]

    def run(self, scenario_id, body):
        """{point: observation} for one scenario, or the failure reason."""
        steps, points = body["steps"], body["points"]
        self.call("begin", {"scenario_id": scenario_id, "step_count": len(steps)})
        captured = {}
        for index, step in enumerate(steps):
            anchored = {p: d["components"] for p, d in points.items() if d["after_step"] == index}
            reply = self.call("step", {"scenario_id": scenario_id, "index": index, "step": step, "points": anchored})
            if "failure" in reply:
                return reply["failure"]["reason"]
            got = {record["point"]: record["observation"] for record in reply["observations"]}
            if set(got) != set(anchored):
                raise RuntimeError(f"step {index} returned points {sorted(got)}, expected {sorted(anchored)}")
            captured.update(got)
        return captured

    def close(self):
        self.call("shutdown", {})
        self.process.stdin.close()
        self.process.wait(10)


def run_side(side, root):
    slots = driver_entry(side)["slots"]
    client = DriverClient(side, root, slots)
    try:
        return {sid: client.run(sid, body) for sid, body in
                ((make_pool.scenario_id(b), b) for b in make_pool.SCENARIOS.values())}
    finally:
        client.close()


def fields(observation):
    """`result.ok` as {status, header:<name>, body} -> canonical text of each value."""
    entries = dict(observation["result"]["ok"]["$map"])
    out = {"status": json.dumps(entries["status"]), "body": json.dumps(entries["body"], sort_keys=True)}
    for name, value in entries["headers"]["$map"]:
        out[f"header:{name}"] = json.dumps(value)
    return out


def contract_view():
    """Expected statuses and excluded headers, keyed by scenario and point."""
    expected, excluded = {}, {}
    for rule in CONTRACT["rules"].values():
        point, _, path = rule["selector"]["path"].partition(":")
        if rule["category"] == "must-change" and path == '$.result.ok{"status"}':
            status = dict(rule["expected"]["result"]["ok"]["$map"])["status"]
            expected[(NAMES[rule["selector"]["scenario"]], point)] = json.dumps(status)
        elif rule["category"] == "excluded" and path.startswith('$.result.ok{"headers"}{'):
            scope = rule["selector"].get("scenario"), point
            excluded.setdefault(scope, set()).add(json.loads(path[len('$.result.ok{"headers"}{'):-1]))
        else:
            raise ValueError(f"run_targets.py does not apply rule {rule}")
    return expected, excluded


def excluded_headers(excluded, scenario, point):
    return excluded.get((None, point), set()) | excluded.get((scenario, point), set())


def reproduces(baseline, replay):
    """Compare complete observations, preserving ordered maps and masking selected values only."""
    _, excluded = contract_view()
    if baseline.keys() != replay.keys():
        return False
    for sid, points in baseline.items():
        other = replay[sid]
        if isinstance(other, str) or points.keys() != other.keys():
            return False
        for point, observation in points.items():
            names = excluded_headers(excluded, sid, point)
            expected, actual = observation, other[point]
            if names:
                expected_headers = header_entries(expected)
                actual_headers = header_entries(actual)
                if expected_headers is not None and actual_headers is not None:
                    counts = {name: (sum(key == name for key, _ in expected_headers),
                                     sum(key == name for key, _ in actual_headers)) for name in names}
                    shared = {name for name, pair in counts.items() if pair == (1, 1)}
                    one_sided = {name for name, pair in counts.items() if pair in ((0, 1), (1, 0))}
                    expected = mask_headers(expected, expected_headers, shared, one_sided)
                    actual = mask_headers(actual, actual_headers, shared, one_sided)
            if json.dumps(expected, sort_keys=True) != json.dumps(actual, sort_keys=True):
                return False
    return True


def header_entries(observation):
    result = observation["result"].get("ok")
    if not isinstance(result, dict):
        return None
    headers = [value for key, value in result.get("$map", ()) if key == "headers"]
    return headers[0]["$map"] if len(headers) == 1 else None


def mask_headers(observation, entries, shared, one_sided):
    if not (shared or one_sided):
        return observation
    result = observation["result"]
    value = result["ok"]
    masked = [[name, None if isinstance(name, str) and name in shared else field]
              for name, field in entries if not isinstance(name, str) or name not in one_sided]
    return {**observation, "result": {**result, "ok": {**value, "$map": [
        [key, {**item, "$map": masked} if key == "headers" else item]
        for key, item in value["$map"]
    ]}}}


def differences(baseline, target):
    must_change, excluded = contract_view()
    diffs, failed = set(), set()
    for sid, points in baseline.items():
        name = NAMES[sid]
        if isinstance(target[sid], str):
            failed.add(name)
            continue
        for point, observation in points.items():
            want, got = fields(observation), fields(target[sid][point])
            if (name, point) in must_change:
                want["status"] = must_change[(name, point)]
            removed = {f"header:{name}" for name in excluded_headers(excluded, sid, point)}
            for field in set(want) | set(got):
                if field not in removed and want.get(field) != got.get(field):
                    diffs.add((name, point, field))
    return diffs, failed


def main(targets):
    targets = targets or list(EXPECTED)
    unknown = [p for p in targets if p not in EXPECTED]
    if unknown:
        print(f"unknown targets: {unknown}", file=sys.stderr)
        return 2
    ok = True
    with tempfile.TemporaryDirectory() as temp:
        root = os.path.join(temp, "project")
        stage.stage_original(root)
        baseline = run_side("original", root)
        failed = [NAMES[sid] for sid, points in baseline.items() if isinstance(points, str)]
        again = run_side("original", root)
        reproduced = not failed and reproduces(baseline, again)
        print(f"original: {len(ALL_POINTS)} points, failures {failed or 'none'}, "
              f"reproduces {'yes' if reproduced else 'NO'}")
        ok = reproduced
        for target in targets:
            out = os.path.join(temp, f"out-{target}")
            stage.stage_target(target, out)
            got = differences(baseline, run_side("target", out))
            verdict = "as frozen" if got == EXPECTED[target] else "UNEXPECTED"
            ok &= got == EXPECTED[target]
            listed = ", ".join(f"{s}/{p}/{f}" for s, p, f in sorted(got[0])) or "-"
            print(f"{target}: {verdict}; failed scenarios {sorted(got[1]) or '-'}; differences {listed}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
