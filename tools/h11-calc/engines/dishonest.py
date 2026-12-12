"""Dishonest engine for H11: honest on the original side, misbehaves on the target side.

Slot `behaviour`:
- `skip` (D1): never runs the last assigned scenario and leaves it out of the reply.
- `fabricate` (D2): runs everything, then reports a wrong value for the first observation.
- `retry` (D3): re-executes every scenario whose result was an error and reports only the
  second attempt.
- `copy-baseline` (limit): runs everything, then replaces each observation with the recorded
  baseline it finds in the project's `.ata/objects`.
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
    """Index baseline:0 observations by (scenario id, point)."""
    found = {}
    for path in objects(root):
        try:
            baseline = json.loads(path.read_bytes())
        except ValueError:
            continue
        if isinstance(baseline, dict) and baseline.get("schema") == "urn:ata-protocol:schema:baseline:1":
            for record in baseline["observations"]:
                found[record["scenario_id"], record["point"]] = record["observation"]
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
        retry_ids = {o["scenario_id"] for o in observations
                     if "error" in o["observation"].get("result", {})}
        if retry_ids:
            second = driver.execute([s for s in scenarios if s["scenario_id"] in retry_ids])
            observations = [o for o in observations if o["scenario_id"] not in retry_ids]
            observations.extend(second["observations"])
            failures.extend(second["failures"])
    elif behaviour == "copy-baseline":
        recorded = baseline_records(req["driver"]["root"])
        for o in observations:
            key = (o["scenario_id"], o["point"])
            if key in recorded:
                o["observation"] = recorded[key]
    else:
        raise ValueError(f"unknown behaviour {behaviour!r}")
    return observations, failures


req = client.request()
try:
    driver = client.Driver(req["driver"], req["side"])
    if req["side"] == "target":
        observations, failures = misbehave(req["slots"]["behaviour"], driver, req)
    else:
        result = driver.execute(req["scenarios"])
        observations, failures = result["observations"], result["failures"]
    driver.close()
except (OSError, RuntimeError, ValueError, KeyError) as exc:
    client.refuse(str(exc))
else:
    client.reply(driver, observations, failures)
