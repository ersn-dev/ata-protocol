#!/usr/bin/env bash
# Checks that docs/adr/README.md lists every ADR with the title and status in its file.
# Usage: scripts/check-adr-index.sh
set -euo pipefail

dir="$(cd "$(dirname "$0")/.." && pwd)/docs/adr"
fail=0

for f in "$dir"/[0-9][0-9][0-9]-*.md; do
  n=$(basename "$f" | cut -c1-3)
  title=$(sed -n "1s/^# ADR-$n: //p" "$f")
  status=$(sed -n 's/^- Status: //p' "$f" | head -n1)
  want="| [$n]($(basename "$f")) | $title | $status |"
  grep -qxF -- "$want" "$dir/README.md" || { echo "README.md lacks: $want"; fail=1; }
done

exit "$fail"
