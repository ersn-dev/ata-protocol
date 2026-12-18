#!/bin/bash
# eval.sh <candidate-dir> <result-dir> [cases.json]   (runs inside the pilot-eval container)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cand=$1; res=$2; cases=${3:-$here/cases.json}
work=$(mktemp -d /tmp/pilot-eval.XXXXXX)
mkdir -p "$work/runner"
javac -encoding UTF-8 -d "$work/runner" "$here/EvalRunner.java"
export JAVA_TOOL_OPTIONS=-Dfile.encoding=UTF-8
java -Dfile.encoding=UTF-8 -Dpilot.caseTimeout="${PILOT_CASE_TIMEOUT:-5}" \
  -Dpilot.totalTimeout="${PILOT_EVAL_TOTAL_TIMEOUT:-300}" -Dpilot.jobs="${PILOT_EVAL_JOBS:-1}" -cp "$work/runner" pilot.eval.EvalRunner "$cand" "$cases" "$res" "$work/cand" 2>&1 | grep -v '^Picked up JAVA_TOOL_OPTIONS'
rm -rf "$work"
