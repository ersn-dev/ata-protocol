#!/usr/bin/env python3
"""Keep the GitHub Issues radar consistent with the repository's issue label and radar rules.

Usage:
  radar.py sync [--dry-run]        derive status:active from open PRs; strip radar labels from closed issues
  radar.py exclusive ISSUE LABEL   keep LABEL as the issue's only priority:* label
  radar.py audit                   report rule violations; exit 1 if any

Requires an authenticated `gh`; the repository comes from GH_REPO or the current checkout.
"""

import json
import re
import subprocess
import sys

PRIORITIES = ("priority:urgent", "priority:current", "priority:planned", "priority:someday")
ACTIVE = "status:active"
RETIRED = ("priority:now", "priority:next", "status:blocked")
MAX_URGENT = 3
MAX_ACTIVE = 2
REFERENCE = re.compile(r"(?i)\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?|refs?)\s*:?\s+#(\d+)\b")


def gh(*args, dry_run=False):
    if dry_run:
        print("would run: gh " + " ".join(args))
        return ""
    return subprocess.run(
        ["gh", *args], check=True, capture_output=True, text=True
    ).stdout


def gh_json(*args):
    return json.loads(gh(*args) or "null")


def issues(state, label=None):
    args = ["issue", "list", "--state", state, "--limit", "1000", "--json", "number,labels"]
    if label:
        args += ["--label", label]
    return {
        item["number"]: {label["name"] for label in item["labels"]} for item in gh_json(*args)
    }


def open_issue_details():
    return gh_json(
        "issue", "list", "--state", "open", "--limit", "1000", "--json", "number,labels,body"
    )


def referenced_by_open_prs():
    """Issue numbers that an open (including draft) pull request closes or references."""
    refs = set()
    for pr in gh_json(
        "pr", "list", "--state", "open", "--limit", "1000",
        "--json", "number,body,closingIssuesReferences",
    ):
        refs.update(ref["number"] for ref in pr["closingIssuesReferences"])
        refs.update(int(n) for n in REFERENCE.findall(pr["body"] or ""))
    return refs


def open_blockers(number):
    blockers = gh_json("api", f"repos/{{owner}}/{{repo}}/issues/{number}/dependencies/blocked_by")
    return [b["number"] for b in blockers if b["state"] == "open"]


def edit(number, add=(), remove=(), dry_run=False):
    args = ["issue", "edit", str(number)]
    for label in add:
        args += ["--add-label", label]
    for label in remove:
        args += ["--remove-label", label]
    if len(args) > 3:
        gh(*args, dry_run=dry_run)


def sync(dry_run):
    open_issues = issues("open")
    wanted = referenced_by_open_prs() & open_issues.keys()
    for number, labels in sorted(open_issues.items()):
        active = ACTIVE in labels
        if number in wanted and not active:
            edit(number, add=[ACTIVE], dry_run=dry_run)
        elif number not in wanted and active:
            edit(number, remove=[ACTIVE], dry_run=dry_run)
    radar = set(PRIORITIES) | {ACTIVE}
    for label in sorted(radar):
        for number in sorted(issues("closed", label)):
            edit(number, remove=[label], dry_run=dry_run)


def exclusive(number, label):
    if label not in PRIORITIES:
        sys.exit(f"{label!r} is not a priority label")
    labels = gh_json("issue", "view", str(number), "--json", "labels")["labels"]
    others = [item["name"] for item in labels if item["name"] in PRIORITIES and item["name"] != label]
    edit(number, remove=others)


def audit():
    errors, warnings = [], []
    existing = {item["name"] for item in gh_json("label", "list", "--limit", "1000", "--json", "name")}
    errors += [f"retired label {label!r} still exists" for label in RETIRED if label in existing]
    errors += [f"label {label!r} is missing" for label in (*PRIORITIES, ACTIVE) if label not in existing]

    open_items = open_issue_details()
    open_issues = {
        item["number"]: {label["name"] for label in item["labels"]} for item in open_items
    }
    if empty_bodies := sorted(
        item["number"] for item in open_items if not (item.get("body") or "").strip()
    ):
        errors.append(f"open issues with empty body: {empty_bodies}")
    for number, labels in sorted(open_issues.items()):
        priorities = sorted(labels & set(PRIORITIES))
        if len(priorities) > 1:
            errors.append(f"#{number} has several priority labels: {', '.join(priorities)}")
        if not priorities:
            warnings.append(f"#{number} is untriaged (no priority label)")

    urgent = sorted(n for n, labels in open_issues.items() if "priority:urgent" in labels)
    if len(urgent) > MAX_URGENT:
        errors.append(f"{len(urgent)} urgent issues (limit {MAX_URGENT}): {urgent}")
    for number in urgent:
        if blockers := open_blockers(number):
            errors.append(f"urgent #{number} is blocked by open {blockers}; raise the blocker instead")

    active = sorted(n for n, labels in open_issues.items() if ACTIVE in labels)
    stale = sorted(set(active) - referenced_by_open_prs())
    if stale:
        errors.append(f"{ACTIVE} without an open pull request: {stale} (run sync)")
    if len(active) > MAX_ACTIVE:
        warnings.append(f"{len(active)} active issues (guideline {MAX_ACTIVE}): {active}")

    radar = set(PRIORITIES) | {ACTIVE}
    for label in sorted(radar):
        if closed := sorted(issues("closed", label)):
            errors.append(f"closed issues still labeled {label!r}: {closed} (run sync)")

    for line in warnings:
        print(f"warning: {line}")
    for line in errors:
        print(f"error: {line}")
    if errors:
        sys.exit(1)
    print("radar: consistent")


def main():
    args = sys.argv[1:]
    if args == ["sync"] or args == ["sync", "--dry-run"]:
        sync(dry_run=len(args) == 2)
    elif len(args) == 3 and args[0] == "exclusive" and args[1].isdigit():
        exclusive(int(args[1]), args[2])
    elif args == ["audit"]:
        audit()
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
