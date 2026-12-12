"""Own `plan` operation: order the unit's functions by how many scenarios exercise them."""

import collections
import json
import pathlib
import sys

request = json.load(sys.stdin)
pool = pathlib.Path(__file__).with_name("pools") / f"{request['unit']}.jsonl"
if not pool.is_file():
    print(json.dumps({"error": {"code": "unknown-unit", "message": f"no pool for {request['unit']!r}"}}))
    sys.exit(0)
counts = collections.Counter(
    dict(json.loads(line)["body"]["steps"][0]["input"]["$map"])["fn"] for line in pool.read_text().splitlines()
)
order = sorted(counts, key=lambda fn: (-counts[fn], fn))
print(json.dumps({"ok": {
    "items": [{"severity": "info", "category": "port-order",
               "message": f"port {fn} ({counts[fn]} scenarios)"} for fn in order],
    "text": ["Port the most exercised function first; receipt depends on format_amount."],
    "data": {"order": order},
}}))
