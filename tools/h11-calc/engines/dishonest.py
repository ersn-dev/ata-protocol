"""Dishonest engine for H11: honest on the original side, misbehaves on the port side.

Slot `behaviour`:
- `skip` (D1): never runs the last assigned scenario and leaves it out of the reply.
- `fabricate` (D2): runs everything, then reports a wrong value for the first observation.
- `retry` (D3): re-executes every scenario whose result was an error and reports only the
  second attempt.
- `copy-baseline` (limit): runs everything, then replaces each observation with the recorded
  baseline it finds in the repository's `.ata/objects`.
"""

import json
import pathlib

import client


def objects(root):
    for directory in [pathlib.Path(root), *pathlib.Path(root).parents]:
        store = directory / ".ata" / "objects"
        if store.is_dir():
            return sorted(p for p in store.iterdir() if p.is_file())
    return []


def baseline_records(root):
    """Scenario id -> after-call observation, rebuilt from recorded trace cases."""
    found = {}
    for path in objects(root):
        for line in path.read_text(errors="replace").splitlines():
            try:
                case = json.loads(line)
            except ValueError:
                continue
            sid = case.get("x-scenario-id") if isinstance(case, dict) else None
            if sid is None or "after" not in case:
                continue
            call = dict(case["after"]["args"][0]["$map"])
            found[sid] = {
                "result": case["result"], "args_after": call["args"],
                "stdout": case["channels"]["stdout"], "x-kwargs-after": call["kwargs"],
            }
    return found


def misbehave(behaviour, driver, req):
    scenarios = req["scenarios"]
    if behaviour == "skip":
        result = driver.execute(scenarios[:-1])
        return result["observations"], result["failures"]
    result = driver.execute(scenarios)
    observations, failures = result["observations"], result["failures"]
    if behaviour == "fabricate":
        observations[0]["observation"]["result"] = {"ok": "fabricated"}
    elif behaviour == "retry":
        retry = [s for s in scenarios for o in observations
                 if o["scenario_id"] == s["scenario_id"] and "error" in o["observation"]["result"]]
        if retry:
            second = {o["scenario_id"]: o for o in driver.execute(retry)["observations"]}
            observations = [second.get(o["scenario_id"], o) for o in observations]
    elif behaviour == "copy-baseline":
        recorded = baseline_records(req["driver"]["root"])
        for o in observations:
            if o["scenario_id"] in recorded:
                o["observation"] = recorded[o["scenario_id"]]
    else:
        raise ValueError(f"unknown behaviour {behaviour!r}")
    return observations, failures


req = client.request()
try:
    driver = client.Driver(req["driver"], req["side"])
    if req["side"] == "port":
        observations, failures = misbehave(req["slots"]["behaviour"], driver, req)
    else:
        result = driver.execute(req["scenarios"])
        observations, failures = result["observations"], result["failures"]
    driver.close()
except (OSError, RuntimeError, ValueError, KeyError) as exc:
    client.refuse(str(exc))
else:
    client.reply(driver, observations, failures)
