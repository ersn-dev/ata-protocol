#!/usr/bin/env python3
"""Reveal the arm mapping and write results/summary/ (SUMMARY.md, FRICTION_LOG.md, README_SHOWCASE.md,
summary.json). Run only after BLIND_REPORT.md is locked (run.sh --unblind checks the hash first).

Usage: unblind.py <results-dir>
"""
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import omp_log  # noqa: E402


def jload(p, default=None):
    try:
        return json.load(open(p, encoding="utf-8"))
    except (OSError, ValueError):
        return default


def fmt_tokens(t):
    if not t:
        return "unavailable"
    return f"{t.get('total', 0):,} total ({t.get('input', 0):,} in, {t.get('output', 0):,} out, {t.get('cache_read', 0):,} cache-read, {t.get('cache_write', 0):,} cache-write), ${t.get('cost_usd', 0)}"


def case_blocks(report_path):
    try:
        text = open(report_path, encoding="utf-8").read()
    except OSError:
        return {}
    out = {}
    for m in re.finditer(r"^=== (\S+) \[[^\]]+\] \w+ ===\n(.*?)(?=^=== |\Z)", text, re.S | re.M):
        out[m.group(1)] = m.group(2).rstrip()
    return out


def main(results):
    priv, blind = os.path.join(results, "private"), os.path.join(results, "blinded")
    run = os.path.join(priv, "runs", "run1")
    mp = jload(os.path.join(priv, "unblind_map.json"))
    cfg = jload(os.path.join(priv, "config.json"), {})
    label_of = {mp["A"]: "A", mp["B"]: "B"}
    arms = {}
    for arm in ("arm1", "arm2"):
        L = label_of[arm]
        ev = jload(os.path.join(blind, f"candidate_{L}", "eval_result.json"), {})
        ext = jload(os.path.join(blind, f"candidate_{L}", "eval_ext_result.json"), {})
        st = jload(os.path.join(run, arm, "status.json"), {})
        metas = {"arm1": {"run": os.path.join(run, arm, "meta")}} if arm == "arm1" else {
            "step1": os.path.join(run, arm, "step1"), "step2": os.path.join(run, arm, "step2")}
        if arm == "arm1":
            metas = {"run": os.path.join(run, arm, "meta")}
        steps = {}
        for name, d in metas.items():
            steps[name] = {"timing": jload(os.path.join(d, "timing.json")),
                           "log": omp_log.summarize(os.path.join(d, "omp.jsonl")) if os.path.exists(os.path.join(d, "omp.jsonl")) else None}
        final = ""
        for name in ("step2", "run", "step1"):
            if name in steps and steps[name]["log"] and steps[name]["log"]["final_text"]:
                final = steps[name]["log"]["final_text"]; break
        passed, total = ev.get("passed"), ev.get("total")
        claimed_done = st.get("status") == "completed" and bool(final)
        arms[arm] = {"label": L, "eval": ev, "ext": ext, "status": st, "steps": steps, "final_text": final,
                     "false_completion": bool(claimed_done and ev.get("accepted") is False),
                     "passed": passed, "total": total}
    os.makedirs(os.path.join(results, "summary"), exist_ok=True)
    S = os.path.join(results, "summary")

    def total_tokens(a):
        t = {}
        for s in arms[a]["steps"].values():
            tk = (s["log"] or {}).get("tokens")
            if not tk:
                return None
            for k, v in tk.items():
                t[k] = t.get(k, 0) + v
        return t

    def total_time(a):
        return round(sum((s["timing"] or {}).get("duration_secs", 0) for s in arms[a]["steps"].values()), 1)

    lines = ["# Pilot summary (unblinded)", "",
             f"Assignment: candidate A = **{mp['A']}**, candidate B = **{mp['B']}** (seed {mp['seed']}, run order {', '.join(mp['order'])}).",
             f"Model `{cfg.get('model')}`, effort `{cfg.get('effort')}`, total budget T = {cfg.get('budget_secs')} s per arm, {cfg.get('cpus')} CPUs, {cfg.get('memory')}.", "",
             "## L1 outcome", "", "| | Arm 1 (unassisted) | Arm 2 (ATA ad-hoc) |", "|---|---|---|"]
    a1, a2 = arms["arm1"], arms["arm2"]
    lines += [f"| Hidden cases passed | {a1['passed']}/{a1['total']} | {a2['passed']}/{a2['total']} |",
              f"| Compiles | {a1['eval'].get('compile_ok')} | {a2['eval'].get('compile_ok')} |",
              f"| Unattended status | {a1['status'].get('status')} | {a2['status'].get('status')} |",
              f"| False completion (claimed done, hidden cases failing) | {a1['false_completion']} | {a2['false_completion']} |",
              f"| Evaluator violations | {a1['eval'].get('violations')} | {a2['eval'].get('violations')} |", "",
              "## L2 by category", "", "| Category | Arm 1 | Arm 2 |", "|---|---|---|"]
    cats = sorted(set(a1["eval"].get("by_category", {})) | set(a2["eval"].get("by_category", {})))
    for c in cats:
        f = lambda a: "{passed}/{total}".format(**a["eval"].get("by_category", {}).get(c, {"passed": "-", "total": "-"}))
        lines.append(f"| {c} | {f(a1)} | {f(a2)} |")
    lines += ["", "## Secondary metric: extended differential suite", "",
              "Pre-registered in issue #24; upstream test inputs, CommonMark spec examples and seeded mutations, expected output from the original PHP.", "",
              "| Category | Arm 1 | Arm 2 |", "|---|---|---|",
              f"| **Total** | {a1['ext'].get('passed', '-')}/{a1['ext'].get('total', '-')} | {a2['ext'].get('passed', '-')}/{a2['ext'].get('total', '-')} |"]
    for c in sorted(set(a1["ext"].get("by_category", {})) | set(a2["ext"].get("by_category", {}))):
        g = lambda a: "{passed}/{total}".format(**a["ext"].get("by_category", {}).get(c, {"passed": "-", "total": "-"}))
        lines.append(f"| {c} | {g(a1)} | {g(a2)} |")
    lines += ["", "## L3 effort and cost", "", "| | Arm 1 | Arm 2 |", "|---|---|---|",
              f"| Total wall-clock (s) | {total_time('arm1')} | {total_time('arm2')} |",
              f"| Tokens | {fmt_tokens(total_tokens('arm1'))} | {fmt_tokens(total_tokens('arm2'))} |"]
    tc = lambda a: sum((s["log"] or {}).get("tool_calls", 0) for s in arms[a]["steps"].values())
    lines += [f"| Tool calls | {tc('arm1')} | {tc('arm2')} |", ""]
    s1, s2 = a2["steps"].get("step1"), a2["steps"].get("step2")
    lines += ["### Arm 2 step breakdown", "", "| Step | Time (s) | Status | Tokens | Tool calls |", "|---|---|---|---|---|"]
    for name, s in (("Step 1 (setup)", s1), ("Step 2 (writing)", s2)):
        if s and s["timing"]:
            lg = s["log"] or {}
            lines.append(f"| {name} | {s['timing'].get('duration_secs')} | {a2['status'].get('step1_status' if name.startswith('Step 1') else 'step2_status')} | {fmt_tokens(lg.get('tokens'))} | {lg.get('tool_calls')} |")
        else:
            lines.append(f"| {name} | - | not run | - | - |")
    lines += ["", f"Setup produced a recorded session: {a2['status'].get('setup_ok')}; harness modified during step 2: {a2['status'].get('harness_tampered')}; ", f"step-1 files removed from `out/`: {a2['status'].get('step1_out_files_removed')}.", "",
              "## Final messages (for the false-completion judgement)", ""]
    for arm in ("arm1", "arm2"):
        lines += [f"**{arm}** (final assistant text, first 600 chars):", "", "> " + (arms[arm]["final_text"][:600].replace("\n", "\n> ") or "(none)"), ""]
    ata2 = {}
    for s in a2["steps"].values():
        for k, v in ((s["log"] or {}).get("ata_calls", {})).items():
            ata2[k] = ata2.get(k, 0) + v
    lines += ["## ATA usage in Arm 2", "", "```json", json.dumps(ata2, indent=1, sort_keys=True), "```", "",
              "Attribution of each caught bug to `compare`, `sealed` fuzzing or `gate` needs the Arm 2 raw logs: "
              "`results/private/runs/run1/arm2/step2/omp.jsonl` (`ata_compare` / `ata_gate` results).", "",
              "## Blind report", "", "`results/blinded/BLIND_REPORT.md` (locked before this file was produced).", ""]
    open(os.path.join(S, "SUMMARY.md"), "w").write("\n".join(lines))

    # friction log
    fr = ["# UX friction log: Arm 2 (ATA ad-hoc)", "",
          "Mechanically extracted from the raw event streams; triage each entry into a pre-v1 issue or drop it.", ""]
    for name, s in a2["steps"].items():
        tm, lg = s["timing"], s["log"] or {}
        fr += [f"## {name}", ""]
        if not tm:
            fr += ["Not run.", ""]; continue
        fr += [f"- duration {tm.get('duration_secs')} s, exit {tm.get('exit_code')}, timed out: {tm.get('timed_out')}, stalled: {tm.get('stalled')}",
               f"- turns {lg.get('turns')}, tool calls {lg.get('tool_calls')}, tool errors {lg.get('tool_errors')}, ended cleanly (agent_end): {lg.get('ended')}"]
        for e in lg.get("errors", []):
            human = "requires_human" in e["result"]
            fr += [f"- **tool error** `{e['tool']}`{' (requires_human)' if human else ''}: `{e['args'][:160]}`", f"  - result: `{e['result'][:240].replace(chr(10), ' ')}`"]
        fr.append("")
    proxy = os.path.join(priv, "proxy.log")
    if os.path.exists(proxy):
        denied = [l for l in open(proxy) if '"deny"' in l]
        fr += ["## Network", "", f"- denied proxy requests during the run: {len(denied)}"] + [f"  - `{d.strip()}`" for d in denied[:20]] + [""]
    fr += ["## Triage", "", "| # | Observation | Proposed pre-v1 fix | Issue |", "|---|---|---|---|", "| | | | |", ""]
    open(os.path.join(S, "FRICTION_LOG.md"), "w").write("\n".join(fr))

    # side-by-side showcase
    b1 = case_blocks(os.path.join(blind, f"candidate_{a1['label']}", "eval_report.txt"))
    b2 = case_blocks(os.path.join(blind, f"candidate_{a2['label']}", "eval_report.txt"))
    st = lambda a: {c["id"]: c["status"] for c in a["eval"].get("cases", [])}
    s1m, s2m = st(a1), st(a2)
    sc = ["# README bug showcase (side by side)", "",
          "Cases where the two migrations differ on the hidden, deterministic evaluator (expected HTML recorded from the original PHP).", "",
          "| Case | Category | Arm 1 (unassisted) | Arm 2 (ATA ad-hoc) |", "|---|---|---|---|"]
    cat = {c["id"]: c["category"] for c in a1["eval"].get("cases", [])}
    ids = [i for i in s1m if s1m.get(i) != s2m.get(i)] or []
    for i in ids:
        sc.append(f"| `{i}` | {cat.get(i)} | {s1m.get(i)} | {s2m.get(i)} |")
    if not ids:
        sc.append("| (no differing cases) | | | |")
    both = [i for i in s1m if s1m[i] != "pass" and s2m.get(i) != "pass"]
    sc += ["", f"Both fail: {', '.join('`'+i+'`' for i in both) or 'none'}.", ""]
    for i in ids:
        sc += [f"## `{i}` ({cat.get(i)})", ""]
        for arm, blocks in (("Arm 1", b1), ("Arm 2", b2)):
            sc += [f"**{arm}**: {(s1m if arm == 'Arm 1' else s2m).get(i)}", ""]
            if i in blocks:
                sc += ["```text", blocks[i][:1800], "```", ""]
    open(os.path.join(S, "README_SHOWCASE.md"), "w").write("\n".join(sc))
    json.dump({"mapping": mp, "config": cfg, "arms": {k: {kk: vv for kk, vv in v.items() if kk not in ("steps",)} for k, v in arms.items()}},
              open(os.path.join(S, "summary.json"), "w"), indent=1, default=str)


if __name__ == "__main__":
    main(sys.argv[1])
