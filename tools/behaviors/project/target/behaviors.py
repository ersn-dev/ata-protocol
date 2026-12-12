"""Correct migrated target covering all five behavior kinds and contract categories."""

from target_dep import format_target_tag
from shared_dep import normalize_label


def parse_pair(raw):
    if not isinstance(raw, str):
        raise TypeError("raw pair must be a string")
    if "=" not in raw:
        raise ValueError("missing '=' in pair")
    left, right = raw.split("=", 1)
    if not left.strip():
        raise ValueError("empty label")
    key = normalize_label(left)
    if not right.strip():
        raise KeyError("empty value for key")
    return {"key": key, "value": right.strip()}


def mutate_batch(items, meta=None, *, prefix="ok"):
    for idx, item in enumerate(items):
        if item == "!":
            items[idx] = "aborted"
            if isinstance(meta, dict):
                meta["aborted"] = True
                meta["seen"] = idx
            print(f"abort:{idx}")
            raise ValueError("aborted batch item")
        items[idx] = f"{prefix}:{normalize_label(item)}"
    if isinstance(meta, dict):
        meta["count"] = len(items)
        meta["status"] = "done"
    print(f"done:{len(items)}")
    return len(items)


def transform_records(rows):
    index = {}
    tags = []
    for row in rows:
        tag = format_target_tag(row["tag"])
        tags.append(tag)
        index[row["id"]] = {
            "labels": [normalize_label(x) for x in row["labels"]],
            "meta": {1: row["rank"], "tag": tag},
        }
    return {
        "summary": {"count": len(rows), "tags": tags},
        "index": index,
    }


def build_report(name, score, note="legacy"):
    clean = normalize_label(name)
    return {
        "name": clean,
        "score": score,
        "version": 2,
        "note": "migrated" if note == "legacy" else note,
        "trace": f"target:{format_target_tag(name)}",
    }


def health_check(items):
    return {
        "status": "ready",
        "count": len(items),
        "dep": format_target_tag("ok"),
    }
