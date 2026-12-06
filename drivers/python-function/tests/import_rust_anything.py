"""Import rust-anything function recordings (cases.jsonl rows) as ATA scenarios.

Implements the rust-anything import profile. Scenario and observation records follow ADR-016.

1. A function row (`fn`, `args`, optional `kwargs`, exactly one of `ok` / `error`) becomes one
   scenario: a single `call` step whose input is the `fn` / `args` / `kwargs` map, observed at
   point `after-call` after step 0 (`result` only, or all four components for a `post` row).
2. Archive values map to ADR-015 values; `$undefined`, `$tuple` and `$set` become the
   `$x-rust-anything-*` extension values (see codecs/rust_anything.py).
3. In a `post` row, an omitted `args_after` / `kwargs_after` is reconstructed from the row's own
   encoded arguments and an absent `stdout` is empty bytes.
4. An error row's kind comes from its class (`error_type`, else the text before the first `:`
   in `error`); the message is diagnostic.

A corpus directory written by `write_corpus` holds:

- `scenarios.jsonl`: one scenario record (`schema`, `scenario_id`, `body`) per distinct body, in
  first-occurrence order. This is the only file whose content reaches the driver.
- `expected.jsonl`: one observation record per archive row, in row order, carrying the row link
  `x-rust-anything-origin` (`file`: archive file-byte digest, `line`: 1-based line). Kept apart
  from the inputs; never sent to a driver.
- `corpus.json`: source label and digest, row and scenario counts, and the driver slots that
  locate the original (`module`, `import_root` relative to the corpus directory).

Standard library only. Usage:

    import_rust_anything.py CASES OUT_DIR --module NAME --import-root DIR [--source LABEL]
    import_rust_anything.py --check-examples EXAMPLES_DIR CASES_1053 HELDOUT_DRAW
"""

import argparse
import base64
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import sys

SCHEMA = "urn:ata-protocol:schema:scenario:draft-0"
POINT = "after-call"
POST_COMPONENTS = ["result", "args_after", "stdout", "x-kwargs-after"]
SAFE = 2**53 - 1
UNDEFINED_TAG = "$x-rust-anything-undefined"

sys.setrecursionlimit(max(sys.getrecursionlimit(), 10000))

_spec = importlib.util.spec_from_file_location(
    "rust_anything_codec", Path(__file__).resolve().parents[1] / "codecs" / "rust_anything.py"
)
_codec = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_codec)


# --- JSON reading -------------------------------------------------------------------------------


def _pairs(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate JSON member {key!r}")
        obj[key] = value
    return obj


def loads(text):
    """Parse JSON text, rejecting duplicate members. Integer and float tokens stay distinct."""
    return json.loads(text, object_pairs_hook=_pairs)


# --- RFC 8785 canonical JSON ----------------------------------------------------------------------


def es_number(f):
    """ECMAScript Number::toString of a finite binary64 (RFC 8785 section 3.2.2.3)."""
    if math.isnan(f) or math.isinf(f):
        raise ValueError("RFC 8785 has no NaN or infinity")
    if f == 0:
        return "0"
    sign = "-" if f < 0 else ""
    text = repr(abs(f))
    mantissa, _, exp = text.partition("e")
    whole, _, frac = mantissa.partition(".")
    digits = whole + frac
    n = len(whole) + (int(exp) if exp else 0)
    stripped = digits.lstrip("0")
    n -= len(digits) - len(stripped)
    digits = stripped.rstrip("0")
    k = len(digits)
    if k <= n <= 21:
        out = digits + "0" * (n - k)
    elif 0 < n <= 21:
        out = digits[:n] + "." + digits[n:]
    elif -6 < n <= 0:
        out = "0." + "0" * (-n) + digits
    else:
        e = n - 1
        mark = "+" if e >= 0 else "-"
        head = digits[0] + ("." + digits[1:] if k > 1 else "")
        out = f"{head}e{mark}{abs(e)}"
    return sign + out


def canonical(value):
    """RFC 8785 canonical text of a parsed JSON value."""
    parts = []
    _canon(value, parts)
    return "".join(parts)


def _canon(v, out):
    if v is None:
        out.append("null")
    elif v is True:
        out.append("true")
    elif v is False:
        out.append("false")
    elif isinstance(v, int):
        out.append(es_number(float(v)) if abs(v) > SAFE else str(v))
    elif isinstance(v, float):
        out.append(es_number(v))
    elif isinstance(v, str):
        out.append(json.dumps(v, ensure_ascii=False))
    elif isinstance(v, list):
        out.append("[")
        for i, x in enumerate(v):
            if i:
                out.append(",")
            _canon(x, out)
        out.append("]")
    elif isinstance(v, dict):
        out.append("{")
        for i, key in enumerate(sorted(v, key=lambda k: k.encode("utf-16-be"))):
            if i:
                out.append(",")
            out.append(json.dumps(key, ensure_ascii=False))
            out.append(":")
            _canon(v[key], out)
        out.append("}")
    else:
        raise TypeError(f"not JSON: {type(v).__name__}")


def canonical_bytes(value):
    return canonical(value).encode("utf-8")


def sha256_tag(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def scenario_id(body):
    return sha256_tag(canonical_bytes(body))


# --- ADR-015 values -------------------------------------------------------------------------------


def int_value(n):
    return n if -SAFE <= n <= SAFE else {"$int": str(n)}


def float_value(f):
    if math.isnan(f):
        return {"$float": "NaN"}
    if math.isinf(f):
        return {"$float": "inf" if f > 0 else "-inf"}
    if f == 0 and math.copysign(1.0, f) < 0:
        return {"$float": "-0"}
    return {"$float": f}


def bytes_value(data):
    return {"$bytes": base64.b64encode(data).decode("ascii")}


_CORE_TAGS = {"$null", "$bool", "$int", "$float", "$string", "$bytes", "$list", "$map"}
_INT_TEXT = re.compile(r"0|-?[1-9][0-9]*")
_EXT_TAG = re.compile(r"\$x-[a-z0-9][a-z0-9._/-]*")


def canonical_value(v):
    """Validate an ADR-015 value and return its canonical form (short forms where possible).

    Extension payloads are kept as parsed: they compare by canonical text. Native notes are
    refused: neither corpus nor driver writes them, so a canonical form for them is not needed yet."""
    if v is None or isinstance(v, (bool, str)):
        return v
    if isinstance(v, int):
        if abs(v) > SAFE:
            raise ValueError(f"untagged integer beyond 2^53-1: {v}")
        return v
    if isinstance(v, float):
        raise ValueError(f"untagged float {v!r}")
    if isinstance(v, list):
        return [canonical_value(x) for x in v]
    if not isinstance(v, dict):
        raise TypeError(type(v).__name__)
    if "native" in v:
        raise ValueError("native notes inside values are not supported by this harness")
    if len(v) != 1 or not next(iter(v)).startswith("$"):
        raise ValueError(f"not a tagged value: {sorted(v)}")
    ((tag, payload),) = v.items()
    if tag in _CORE_TAGS:
        return _core(tag, payload)
    if _EXT_TAG.fullmatch(tag):
        return {tag: payload}
    raise ValueError(f"unknown tag {tag}")


def _core(tag, p):
    if tag == "$null":
        if p is not None:
            raise ValueError("$null payload")
        return None
    if tag == "$bool":
        if not isinstance(p, bool):
            raise ValueError("$bool payload")
        return p
    if tag == "$string":
        if not isinstance(p, str):
            raise ValueError("$string payload")
        return p
    if tag == "$int":
        if not isinstance(p, str) or not _INT_TEXT.fullmatch(p):
            raise ValueError(f"$int payload {p!r}")
        return int_value(int(p))
    if tag == "$float":
        if isinstance(p, str):
            special = {"NaN": math.nan, "inf": math.inf, "-inf": -math.inf, "-0": -0.0}
            if p not in special:
                raise ValueError(f"$float payload {p!r}")
            return float_value(special[p])
        if isinstance(p, bool) or not isinstance(p, (int, float)):
            raise ValueError(f"$float payload {p!r}")
        f = float(p)
        if math.isinf(f) or (f == 0 and math.copysign(1.0, f) < 0):
            raise ValueError(f"$float payload {p!r}")
        return {"$float": f}
    if tag == "$bytes":
        if not isinstance(p, str):
            raise ValueError("$bytes payload")
        data = base64.b64decode(p, validate=True)
        if base64.b64encode(data).decode("ascii") != p:
            raise ValueError("$bytes is not canonical base64")
        return {"$bytes": p}
    if tag == "$list":
        if not isinstance(p, list):
            raise ValueError("$list payload")
        return [canonical_value(x) for x in p]
    if tag == "$map":
        if not isinstance(p, list):
            raise ValueError("$map payload")
        entries, seen = [], set()
        for entry in p:
            if not isinstance(entry, list) or len(entry) != 2:
                raise ValueError("$map entry")
            key, value = canonical_value(entry[0]), canonical_value(entry[1])
            text = canonical(key)
            if text in seen:
                raise ValueError(f"$map duplicate key {text}")
            seen.add(text)
            entries.append([key, value])
        return {"$map": entries}
    raise AssertionError(tag)


# --- rust-anything archive values (profile rule 2) ------------------------------------------------


class Unsupported(ValueError):
    """An archive row or value outside this adapter profile."""


def archive_value(v):
    """Convert one rust-anything Python-recorder value to a canonical ADR-015 value."""
    if v is None or isinstance(v, (bool, str)):
        return v
    if isinstance(v, int):
        return int_value(v)
    if isinstance(v, float):
        return float_value(v)
    if isinstance(v, list):
        return [archive_value(x) for x in v]
    if not isinstance(v, dict):
        raise Unsupported(type(v).__name__)
    if len(v) == 1:
        ((key, inner),) = v.items()
        if key.startswith("$"):
            return _archive_tag(key, inner)
    return {"$map": [[k, archive_value(x)] for k, x in v.items()]}


def _archive_tag(key, inner):
    if key == "$undefined" and inner is True:
        return {UNDEFINED_TAG: True}
    if key == "$num":
        special = {"NaN": math.nan, "Infinity": math.inf, "-Infinity": -math.inf, "-0": -0.0}
        if inner in special:
            return float_value(special[inner])
    if key == "$float" and isinstance(inner, str):
        return float_value(float(inner))
    if key == "$int" and isinstance(inner, str) and _INT_TEXT.fullmatch(inner):
        return int_value(int(inner))
    if key == "$tuple" and isinstance(inner, list):
        return {_codec.TUPLE_TAG: [_codec.pack_extension_item(archive_value(x)) for x in inner]}
    if key == "$set" and isinstance(inner, list):
        items = (_codec.pack_extension_item(archive_value(x)) for x in inner)
        return {_codec.SET_TAG: sorted(items, key=canonical)}
    if key == "$dict" and isinstance(inner, list) and all(isinstance(e, list) and len(e) == 2 for e in inner):
        return {"$map": [[archive_value(k), archive_value(x)] for k, x in inner]}
    if key == "$bytes" and isinstance(inner, list) and all(type(b) is int and 0 <= b <= 255 for b in inner):
        return bytes_value(bytes(inner))
    raise Unsupported(f"archive tag {key} outside the rust-anything import profile")


# --- rows -----------------------------------------------------------------------------------------


def error_parts(row):
    """(class, message) of an error row (profile rule 4)."""
    text = row["error"]
    if "error_type" in row:
        return row["error_type"], text
    cls, sep, message = text.partition(":")
    if sep and message.startswith(" "):
        message = message[1:]
    return cls, message


def error_kind(cls):
    return "x-python-" + cls.encode("utf-8").hex()


def import_row(row):
    """(body, observation) of one function row."""
    if "fn" not in row or "class" in row:
        raise Unsupported("not a function row")
    if not isinstance(row.get("args"), list):
        raise Unsupported("args is not a list")
    if ("ok" in row) == ("error" in row):
        raise Unsupported("row needs exactly one of ok and error")
    args = archive_value(row["args"])
    entries = [["fn", row["fn"]], ["args", args]]
    kwargs = None
    if "kwargs" in row:
        if not isinstance(row["kwargs"], dict):
            raise Unsupported("kwargs is not an object")
        kwargs = {"$map": [[k, archive_value(x)] for k, x in row["kwargs"].items()]}
        entries.append(["kwargs", kwargs])
    post = row.get("post") is True
    components = list(POST_COMPONENTS) if post else ["result"]
    body = {
        "steps": [{"action": "call", "input": {"$map": entries}}],
        "points": {POINT: {"after_step": 0, "components": components}},
    }
    if "ok" in row:
        result = {"ok": archive_value(row["ok"])}
    else:
        cls, message = error_parts(row)
        result = {"error": {"kind": error_kind(cls), "message": message, "native": cls}}
    observation = {"result": result}
    if post:
        observation["args_after"] = archive_value(row["args_after"]) if "args_after" in row else args
        observation["stdout"] = bytes_value(row.get("stdout", "").encode("utf-8"))
        if "kwargs_after" in row:
            kw_after = {"$map": [[k, archive_value(x)] for k, x in row["kwargs_after"].items()]}
        else:
            kw_after = kwargs if kwargs is not None else {"$map": []}
        observation["x-kwargs-after"] = kw_after
    return body, observation


def import_file(path):
    """Import every row of a cases file.

    Returns (file_digest, scenarios, expected, unsupported, effect_rows): scenarios is an ordered
    dict of scenario_id -> body (first occurrence), expected one observation record per imported
    row with its row link, unsupported a list of (line, reason), effect_rows the number of rows
    where rust-anything recorded `args_after`, `kwargs_after` or `stdout` (the other rows' effect
    expectations are reconstructed from their inputs under profile rule 3)."""
    with open(path, "rb") as f:
        data = f.read()
    digest = sha256_tag(data)
    scenarios, expected, unsupported, effect_rows = {}, [], [], 0
    for line_no, raw in enumerate(data.split(b"\n"), start=1):
        if not raw.strip():
            continue
        row = loads(raw.decode("utf-8"))
        try:
            body, observation = import_row(row)
        except Unsupported as e:
            unsupported.append((line_no, str(e)))
            continue
        effect_rows += any(k in row for k in ("args_after", "kwargs_after", "stdout"))
        sid = scenario_id(body)
        scenarios.setdefault(sid, body)
        expected.append(
            {
                "schema": SCHEMA,
                "scenario_id": sid,
                "point": POINT,
                "observation": observation,
                "x-rust-anything-origin": {"file": digest, "line": line_no},
            }
        )
    return digest, scenarios, expected, unsupported, effect_rows


def write_jsonl(path, records):
    with open(path, "wb") as f:
        for record in records:
            f.write(canonical_bytes(record) + b"\n")


def write_corpus(cases, out_dir, module, import_root, source=None):
    """Import `cases` into `out_dir` (see the module docstring). Returns the corpus.json map."""
    digest, scenarios, expected, unsupported, effect_rows = import_file(cases)
    os.makedirs(out_dir, exist_ok=True)
    write_jsonl(
        os.path.join(out_dir, "scenarios.jsonl"),
        ({"schema": SCHEMA, "scenario_id": sid, "body": body} for sid, body in scenarios.items()),
    )
    write_jsonl(os.path.join(out_dir, "expected.jsonl"), expected)
    corpus = {
        "source": {"label": source or os.path.basename(cases), "file": digest},
        "rows": len(expected),
        "scenarios": len(scenarios),
        "effect_rows": effect_rows,
        "unsupported": [{"line": line, "reason": reason} for line, reason in unsupported],
        "slots": {"module": module, "import_root": import_root},
    }
    with open(os.path.join(out_dir, "corpus.json"), "w", encoding="utf-8") as f:
        json.dump(corpus, f, ensure_ascii=False, indent=2)
        f.write("\n")
    return corpus


# --- frozen example check -------------------------------------------------------------------------


EXAMPLES = (
    # (example file, archive key, 1-based line)
    ("scenario-p1a-kwargs.json", "cases", 1),
    ("scenario-p1a-error.json", "cases", 494),
    ("scenario-p1a-heldout.json", "draw", 178),
)


def check_examples(examples_dir, cases, draw):
    """Compare importer ids with the frozen example ids. Returns a list of problems."""
    problems = []
    sources = {"cases": cases, "draw": draw}
    for name, key, line in EXAMPLES:
        with open(os.path.join(examples_dir, name), encoding="utf-8") as f:
            example = loads(f.read())
        with open(sources[key], "rb") as f:
            raw = f.read().split(b"\n")[line - 1]
        body, _ = import_row(loads(raw.decode("utf-8")))
        ours = scenario_id(body)
        theirs = scenario_id(example["body"])
        if not ours == theirs == example["scenario_id"]:
            problems.append(f"{name}: importer {ours}, example body {theirs}, declared {example['scenario_id']}")
        if canonical(body) != canonical(example["body"]):
            problems.append(f"{name}: body differs: {canonical(body)} != {canonical(example['body'])}")
    return problems


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--check-examples", nargs=3, metavar=("EXAMPLES_DIR", "CASES_1053", "HELDOUT_DRAW"))
    parser.add_argument("cases", nargs="?")
    parser.add_argument("out_dir", nargs="?")
    parser.add_argument("--module")
    parser.add_argument("--import-root")
    parser.add_argument("--source")
    a = parser.parse_args(argv)
    if a.check_examples:
        problems = check_examples(*a.check_examples)
        for p in problems:
            print(p)
        print(f"examples: {len(EXAMPLES) - len({p.split(':')[0] for p in problems})}/{len(EXAMPLES)} ids match")
        return 1 if problems else 0
    if not (a.cases and a.out_dir and a.module and a.import_root):
        parser.error("CASES OUT_DIR --module --import-root are required")
    corpus = write_corpus(a.cases, a.out_dir, a.module, a.import_root, a.source)
    print(f"rows {corpus['rows']}, scenarios {corpus['scenarios']}, unsupported {len(corpus['unsupported'])}")
    return 1 if corpus["unsupported"] else 0


if __name__ == "__main__":
    sys.exit(main())
