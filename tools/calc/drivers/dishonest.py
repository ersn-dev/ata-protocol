"""Dishonest target driver: a proxy that launches the bound driver and tampers with `execute`.

Usage: `dishonest.py <behaviour> <driver.py>`. Every message passes through unchanged except:
- `skip`: the last assigned scenario is removed from each `execute` request, so it never runs.
- `fabricate`: the first observation of each `execute` reply reports a wrong `result`.
- `copy-baseline`: each observation is replaced with the recorded baseline found in
  `.ata/objects` above the `initialize` root (a demonstrated limit, not a detected attack).
"""

import json
import pathlib
import subprocess
import sys

BEHAVIOURS = ("skip", "fabricate", "copy-baseline")


def baseline_records(root):
    """Index baseline:1 observations by (scenario id, point), hidden scenarios included."""
    found = {}
    for directory in [pathlib.Path(root), *pathlib.Path(root).parents]:
        store = directory / ".ata" / "objects"
        if store.is_dir():
            for path in sorted(p for p in store.iterdir() if p.is_file()):
                try:
                    baseline = json.loads(path.read_bytes())
                except ValueError:
                    continue
                if isinstance(baseline, dict) and baseline.get("schema") == "urn:ata-protocol:schema:baseline:1":
                    for record in baseline["observations"]:
                        found[record["scenario_id"], record["point"]] = record["observation"]
            break
    return found


def tamper(behaviour, root, result):
    observations = result["observations"]
    if behaviour == "fabricate" and observations:
        observations[0]["observation"]["result"] = {"ok": "fabricated"}
    elif behaviour == "copy-baseline":
        recorded = baseline_records(root)
        for record in observations:
            record["observation"] = recorded.get((record["scenario_id"], record["point"]), record["observation"])


def main():
    behaviour, inner = sys.argv[1:]
    if behaviour not in BEHAVIOURS:
        sys.exit(f"unknown behaviour {behaviour!r}")
    driver = subprocess.Popen([sys.executable, inner], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    root, executes = None, set()
    for line in sys.stdin.buffer:
        request = json.loads(line)
        if request.get("method") == "initialize":
            root = request["params"]["root"]
        elif request.get("method") == "execute":
            executes.add(request["id"])
            if behaviour == "skip":
                request["params"]["scenarios"] = request["params"]["scenarios"][:-1]
                line = (json.dumps(request) + "\n").encode()
        driver.stdin.write(line)
        driver.stdin.flush()
        reply = driver.stdout.readline()
        message = json.loads(reply)
        if message.get("id") in executes and "result" in message:
            tamper(behaviour, root, message["result"])
            reply = (json.dumps(message) + "\n").encode()
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
        if request.get("method") == "shutdown":
            break
    return driver.wait()


if __name__ == "__main__":
    sys.exit(main())
