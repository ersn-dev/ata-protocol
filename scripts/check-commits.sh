#!/usr/bin/env bash
# Checks every non-merge commit in a range against the rules in CONTRIBUTING.md.
# Usage: scripts/check-commits.sh <rev-range>   e.g. origin/main..HEAD
set -euo pipefail
export LC_ALL=C

range=${1:?usage: scripts/check-commits.sh <rev-range>}
subject_re='^(feat|fix|docs|refactor|perf|test|build|ci|chore|revert)(\([a-z0-9-]+\))?!?: ([^ .]|[^ ].*[^.])$'
spec_re='^(schemas/|conformance/|docs/spec/)'
fail=0

for c in $(git rev-list --reverse --no-merges "$range"); do
  short=$(git rev-parse --short "$c")
  subject=$(git log -1 --format=%s "$c")
  trailers=$(git log -1 --format='%(trailers:unfold)' "$c")
  author=$(git log -1 --format='%an <%ae>' "$c")
  err() { echo "$short \"$subject\": $1"; fail=1; }

  [[ $subject =~ $subject_re ]] || err "subject is not '<type>(<scope>): <summary>' without a trailing period"
  (( ${#subject} <= 72 )) || err "subject is ${#subject} characters; at most 72"
  grep -qxF "Signed-off-by: $author" <<<"$trailers" || err "no 'Signed-off-by: $author' (git commit -s)"

  changed=$(git diff-tree --root --no-commit-id --name-only -r "$c")
  if grep -qE "$spec_re" <<<"$changed"; then
    issues=$(grep -oE '^Refs: #[0-9]+$' <<<"$trailers" || true)
    adrs=$(grep -oE '^Refs: ADR-[0-9]{3}$' <<<"$trailers" | grep -oE '[0-9]{3}' || true)
    [ -n "$issues" ] || [ -n "$adrs" ] || err "touches the spec; add a 'Refs: #N' or 'Refs: ADR-NNN' trailer"
    for n in $adrs; do
      if git cat-file -e "$c:docs/decisions.md" 2>/dev/null; then
        git show "$c:docs/decisions.md" | grep -qF "<a id=\"adr-$n\"></a>" \
          || err "Refs: ADR-$n is not in docs/decisions.md at this commit"
      else
        git ls-tree -r --name-only "$c" docs/adr | grep -q "^docs/adr/$n-" \
          || err "Refs: ADR-$n has no docs/adr/$n-*.md at this commit"
      fi
    done
  fi
  if grep -qE '^(docs/spec/|docs/decisions\.md$)' <<<"$changed"; then
    crates=$( (grep -E '^crates/[^/]+/' <<<"$changed" || true) | cut -d/ -f2 | sort -u | wc -l )
    if (( crates >= 3 )); then
      err "mixes spec/ADR docs with $crates crates; split spec/ADR edits into their own commit"
    fi
  fi
done

exit "$fail"
