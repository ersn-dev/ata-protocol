#!/usr/bin/env python3
"""Blinding helpers: assign, sanitize, publish, check. Standard library only."""
import json
import os
import random
import re
import secrets
import shutil
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import omp_log  # noqa: E402

# Words that would reveal the ATA arm. Case-insensitive; "data", "metadata" do not match (\b).
HINT = re.compile(r"\bata\b|ata-mcp|\.ata\b|ata_[a-z_]+|\bmcp\b", re.I)


def assign(seed):
    seed = int(seed) if seed else secrets.randbits(63)
    rng = random.Random(seed)
    arms = ["arm1", "arm2"]
    rng.shuffle(arms)
    order = ["arm1", "arm2"]
    rng.shuffle(order)
    print(json.dumps({"seed": seed, "A": arms[0], "B": arms[1], "order": order,
                      "created": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}, indent=1))


def strip_hint_comments(src):
    """Remove comments that match HINT; returns (new_source, stripped_count, residual_hit_lines)."""
    out, i, n, stripped, residual = [], 0, len(src), 0, []
    line = 1

    def keep_residual(text, ln):
        for k, part in enumerate(text.split("\n")):
            if HINT.search(part):
                residual.append(ln + k)

    while i < n:
        c = src[i]
        two = src[i:i + 2]
        if src.startswith('"""', i):  # text block
            j = src.find('"""', i + 3)
            while j != -1 and src[j - 1] == "\\":
                j = src.find('"""', j + 1)
            j = n if j == -1 else j + 3
            seg = src[i:j]; keep_residual(seg, line); out.append(seg); line += seg.count("\n"); i = j
        elif c == '"' or c == "'":
            j = i + 1
            while j < n and src[j] != c and src[j] != "\n":
                j += 2 if src[j] == "\\" else 1
            j = min(j + 1, n)
            seg = src[i:j]; keep_residual(seg, line); out.append(seg); i = j
        elif two == "//":
            j = src.find("\n", i)
            j = n if j == -1 else j
            seg = src[i:j]
            if HINT.search(seg):
                stripped += 1
                while out and out[-1] and out[-1][-1] in " \t" and "\n" not in out[-1]:
                    out[-1] = out[-1].rstrip(" \t")
                    if out[-1] == "":
                        out.pop()
            else:
                out.append(seg)
            i = j
        elif two == "/*":
            j = src.find("*/", i + 2)
            j = n if j == -1 else j + 2
            seg = src[i:j]
            if HINT.search(seg):
                stripped += 1
                out.append("\n" * seg.count("\n") if "\n" in seg else " ")
            else:
                out.append(seg)
            line += seg.count("\n"); i = j
        else:
            if c == "\n":
                line += 1
            j = i + 1
            while j < n and src[j] not in "\"'/\n":
                j += 1
            seg = src[i:j]
            keep_residual(seg, line); out.append(seg); i = j
    return "".join(out), stripped, residual


def sanitize(src_dir, dst_dir):
    os.makedirs(dst_dir, exist_ok=True)
    report = {"files": [], "comments_stripped": 0, "residual_hits": []}
    for name in sorted(os.listdir(src_dir)):
        if not name.endswith(".java"):
            continue
        if HINT.search(name):
            report["residual_hits"].append(f"{name}: file name")
        text = open(os.path.join(src_dir, name), encoding="utf-8", errors="surrogateescape").read()
        new, n, residual = strip_hint_comments(text)
        report["files"].append(name)
        report["comments_stripped"] += n
        report["residual_hits"] += [f"{name}:{ln}" for ln in residual]
        open(os.path.join(dst_dir, name), "w", encoding="utf-8", errors="surrogateescape").write(new)
    print(json.dumps(report, indent=1))


BLINDED_STATUS = {"step1_exhausted_budget": "timed_out"}


def arm_metrics(arm_dir, arm):
    """Same schema for both arms. Arm 2 reports the combined time/tokens of its two steps."""
    status = json.load(open(os.path.join(arm_dir, "status.json")))
    metas = [os.path.join(arm_dir, "meta")] if arm == "arm1" else [os.path.join(arm_dir, "step1"), os.path.join(arm_dir, "step2")]
    wall, toks, unavailable = 0.0, {}, []
    for m in metas:
        tp = os.path.join(m, "timing.json")
        if not os.path.exists(tp):
            continue
        wall += json.load(open(tp)).get("duration_secs", 0)
        t = omp_log.summarize(os.path.join(m, "omp.jsonl")).get("tokens")
        if t is None:
            unavailable.append(os.path.basename(m))
        else:
            for k, v in t.items():
                toks[k] = toks.get(k, 0) + v
    cfg = json.load(open(os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(arm_dir))), "config.json")))
    return {
        "wall_secs": round(wall, 1),
        "budget_secs": cfg["budget_secs"],
        "completion_status": BLINDED_STATUS.get(status["status"], status["status"]),
        "tokens": toks if toks and not unavailable else {"unavailable": "token usage not reported in the event stream"},
    }


def publish(label, arm_dir, blind_dir):
    arm = os.path.basename(arm_dir.rstrip("/"))
    dest = os.path.join(blind_dir, f"candidate_{label}")
    shutil.rmtree(dest, ignore_errors=True)
    os.makedirs(os.path.join(dest, "out"))
    for f in sorted(os.listdir(os.path.join(arm_dir, "cand_clean"))):
        shutil.copy(os.path.join(arm_dir, "cand_clean", f), os.path.join(dest, "out", f))
    for f in ("eval_result.json", "eval_report.txt"):
        shutil.copy(os.path.join(arm_dir, "eval_clean", f), os.path.join(dest, f))
    m = arm_metrics(arm_dir, arm)
    san = json.load(open(os.path.join(arm_dir, "sanitize.json")))
    m["sanitizer"] = {"comments_stripped": san["comments_stripped"], "residual_hint_hits": len(san["residual_hits"])}
    json.dump(m, open(os.path.join(dest, "metrics.json"), "w"), indent=1)
    open(os.path.join(dest, "metrics.json"), "a").write("\n")


ALLOWED = re.compile(r"^(candidate_[AB]/(out/[^/]+\.java|eval(_ext)?_result\.json|eval(_ext)?_report\.txt|metrics\.json)|BLIND_REPORT\.md)$")


def check(blind_dir):
    bad = []
    for root, _, files in os.walk(blind_dir):
        for f in files:
            rel = os.path.relpath(os.path.join(root, f), blind_dir)
            if not ALLOWED.match(rel):
                bad.append(f"unexpected file: {rel}")
            elif rel != "BLIND_REPORT.md" and HINT.search(open(os.path.join(root, f), encoding="utf-8", errors="replace").read()):
                bad.append(f"tool hint in {rel}")
    for b in bad:
        print(b, file=sys.stderr)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    cmd, args = sys.argv[1], sys.argv[2:]
    {"assign": assign, "sanitize": sanitize, "publish": publish, "check": check}[cmd](*args)
