"""Write the http-service scenario pool and its migration contract from the definitions below.

    python3 examples/http-service/make_pool.py          # rewrite pools/drafts.jsonl and contract.json
    python3 examples/http-service/make_pool.py --check  # exit 1 if either file is stale

Scenario ids hash the canonical body (ADR-016); the contract names the main scenario by id
(ADR-020), so both files come from here. Bodies hold only strings, integers, lists and
objects with ASCII member names, for which sorted compact `json.dumps` is RFC 8785 text.
"""

import hashlib
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
POOL = os.path.join(HERE, "pools", "drafts.jsonl")
CONTRACT = os.path.join(HERE, "contract.json")
SCHEMA = "urn:ata-protocol:schema:scenario:0"
UNIT = "drafts"
COMPONENTS = ["result"]


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def value(data):
    """Plain JSON data -> ADR-015 value (objects become `$map`, member order kept)."""
    if isinstance(data, dict):
        return {"$map": [[k, value(v)] for k, v in data.items()]}
    if isinstance(data, list):
        return [value(x) for x in data]
    return data


def request(method, path, body=None, bind=None):
    data = {"method": method, "path": path}
    if body is not None:
        data["body"] = body
    if bind is not None:
        data["bind"] = bind
    return {"action": "request", "input": value(data)}


def scenario(*steps):
    """Steps are (request, point name or None); a named point is captured after its step."""
    points = {}
    for index, (_, point) in enumerate(steps):
        if point is not None:
            points[point] = {"after_step": index, "components": COMPONENTS}
    return {"steps": [step for step, _ in steps], "points": points}


CREATE_UNTITLED = request("POST", "/drafts", {"body": "hello"}, {"draft": ["id"]})
PUBLISH = request("POST", "/drafts/{draft}/publish")
READ = request("GET", "/drafts/{draft}")

# The order is the pool order; the names are for people (run_targets.py prints them).
SCENARIOS = {
    "publish-untitled": scenario(
        (CREATE_UNTITLED, "created"),
        (PUBLISH, "publish-rejected"),
        (READ, "still-draft"),
    ),
    "publish-titled": scenario(
        (request("POST", "/drafts", {"title": "Hello", "body": "world"}, {"draft": ["id"]}), "created"),
        (PUBLISH, "published"),
        (READ, "read-back"),
        (PUBLISH, "republish-conflict"),
    ),
    "title-then-publish": scenario(
        (CREATE_UNTITLED, "created"),
        (request("PATCH", "/drafts/{draft}", {"title": "Named later"}), "titled"),
        (PUBLISH, "published"),
        (request("PATCH", "/drafts/{draft}", {"title": "Too late"}), "edit-refused"),
        (READ, "read-back"),
    ),
    "missing-draft": scenario(
        (request("GET", "/drafts/42"), "not-found"),
    ),
}
MAIN = "publish-untitled"


def scenario_id(body):
    return digest(canonical(body).encode("utf-8"))


def pool_text():
    producer = {"name": "http-service-make-pool", "version": "0.1.0", "digest": digest(open(__file__, "rb").read())}
    lines = []
    for body in SCENARIOS.values():
        entry = {
            "schema": SCHEMA,
            "scenario_id": scenario_id(body),
            "body": body,
            "provenance": [{"producer": producer, "seed": None}],
        }
        lines.append(canonical(entry) + "\n")
    return "".join(lines)


def contract_text():
    rules = {
        "publish-rejected-status": {
            "category": "must-change",
            "selector": {"scenario": scenario_id(SCENARIOS[MAIN]), "path": 'publish-rejected:$.result.ok{"status"}'},
            "expected": {"result": {"ok": {"$map": [["status", 422]]}}},
            "x-reason": "An untitled draft is a client error, not a server failure.",
        }
    }
    points = []
    for body in SCENARIOS.values():
        points.extend(p for p in body["points"] if p not in points)
    for point in points:
        rules[f"request-id-{point}"] = {
            "category": "match-type",
            "selector": {"path": f'{point}:$.result.ok{{"headers"}}{{"x-request-id"}}'},
            "x-reason": "Request ids are per-request correlation tokens: a response has one, in any format.",
        }
    contract = {
        "schema": "urn:ata-protocol:schema:contract:1",
        "unit": UNIT,
        "revision": 1,
        "compare": {"key_order": True, "messages": False},
        "rules": rules,
    }
    return json.dumps(contract, indent=2, ensure_ascii=False) + "\n"


def main():
    wanted = {POOL: pool_text(), CONTRACT: contract_text()}
    if sys.argv[1:] == ["--check"]:
        stale = [path for path, text in wanted.items() if not os.path.isfile(path) or open(path, encoding="utf-8").read() != text]
        for path in stale:
            print(f"stale: {os.path.relpath(path, HERE)}", file=sys.stderr)
        return 1 if stale else 0
    if sys.argv[1:]:
        print(__doc__, file=sys.stderr)
        return 2
    os.makedirs(os.path.dirname(POOL), exist_ok=True)
    for path, text in wanted.items():
        with open(path, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
