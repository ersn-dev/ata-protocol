#!/usr/bin/env python3
"""Summarize an `omp -p --mode json` event stream (one JSON object per line). Standard library only.

Usage: omp_log.py summary <omp.jsonl>
"""
import json
import re
import sys

ATA_TOOL = re.compile(r"\b(?:mcp__)?(ata_[a-z_]+)\b")


def _text(blocks):
    return "".join(b.get("text", "") for b in (blocks or []) if isinstance(b, dict) and b.get("type") == "text")


def events(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if line.startswith("{"):
                    try:
                        yield json.loads(line)
                    except ValueError:
                        pass
    except OSError:
        return


def summarize(path):
    toks = {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "total": 0}
    cost, seen_usage = 0.0, False
    s = {"events": 0, "turns": 0, "tool_calls": 0, "tool_errors": 0, "tools": {}, "ata_calls": {}, "ended": False,
         "final_text": "", "errors": []}
    pending = {}
    for e in events(path):
        s["events"] += 1
        t = e.get("type")
        if t == "turn_start":
            s["turns"] += 1
        elif t == "agent_end":
            s["ended"] = True
        elif t == "message_end" and e.get("message", {}).get("role") == "assistant":
            m = e["message"]
            u = m.get("usage")
            if u:
                seen_usage = True
                toks["input"] += u.get("input", 0); toks["output"] += u.get("output", 0)
                toks["cache_read"] += u.get("cacheRead", 0); toks["cache_write"] += u.get("cacheWrite", 0)
                toks["total"] += u.get("totalTokens", 0)
                cost += (u.get("cost") or {}).get("total", 0.0)
            txt = _text(m.get("content"))
            if txt:
                s["final_text"] = txt
        elif t == "tool_execution_start":
            s["tool_calls"] += 1
            name = e.get("toolName", "?")
            s["tools"][name] = s["tools"].get(name, 0) + 1
            args = json.dumps(e.get("args", {}))
            pending[e.get("toolCallId")] = (name, args)
            for a in set(ATA_TOOL.findall(args + " " + name)):
                s["ata_calls"][a] = s["ata_calls"].get(a, 0) + 1
        elif t == "tool_execution_end":
            name, args = pending.pop(e.get("toolCallId"), (e.get("toolName", "?"), ""))
            res = _text((e.get("result") or {}).get("content")) if isinstance(e.get("result"), dict) else str(e.get("result"))
            if e.get("isError"):
                s["tool_errors"] += 1
                s["errors"].append({"tool": name, "args": args[:300], "result": res[:600]})
    s["tokens"] = dict(toks, cost_usd=round(cost, 4)) if seen_usage else None
    return s


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "summary":
        print(json.dumps(summarize(sys.argv[2]), indent=1))
    else:
        sys.exit("usage: omp_log.py summary <omp.jsonl>")
