#!/bin/bash
# Shared helpers for run.sh and evaluator/prevalidate.sh. Source, do not execute.

PILOT_DIR=${PILOT_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}
PILOT_LABEL=pilot=parsedown-php-java
IMG_ARM1=pilot-parsedown/arm1:local
IMG_ARM2=pilot-parsedown/arm2:local
IMG_GEN=pilot-parsedown/gen:local
IMG_EVAL=pilot-parsedown/eval:local
IMG_PROXY=pilot-parsedown/proxy:local
IMG_ANALYST=pilot-parsedown/analyst:local

: "${PILOT_BUDGET_SECS:=2400}"
: "${PILOT_CPUS:=4}"
: "${PILOT_MEMORY:=8g}"
: "${PILOT_MODEL:=anthropic/claude-opus-5-5}"
: "${PILOT_EFFORT:=medium}"
: "${PILOT_STALL_SECS:=900}"
: "${PILOT_ALLOW_HOSTS:=api.anthropic.com}"
: "${PILOT_EVAL_CPUS:=2}"
: "${PILOT_EVAL_MEMORY:=2g}"

log() { printf '[pilot %s] %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
die() { log "ERROR: $*"; exit 1; }
have_image() { docker image inspect "$1" >/dev/null 2>&1; }

# eval_candidate <candidate-dir> <result-dir> [cases.json]
# Runs the hidden evaluator in the php-free, network-less pilot-eval container. The evaluator
# directory is mounted read-only into this container only.
eval_candidate() {
  local cand=$1 res=$2 cases=${3:-}
  mkdir -p "$res"
  local mounts=(-v "$PILOT_DIR/evaluator:/evaluator:ro" -v "$cand:/candidate:ro" -v "$res:/results")
  local args=(/evaluator/eval.sh /candidate /results)
  [ -n "$cases" ] && { mounts+=(-v "$cases:/cases.json:ro"); args+=(/cases.json); }
  docker run --rm --label "$PILOT_LABEL" --network none --read-only \
    --tmpfs /tmp:rw,exec,nosuid,size=512m --user "$(id -u):$(id -g)" \
    --cpus "$PILOT_EVAL_CPUS" --memory "$PILOT_EVAL_MEMORY" ${PILOT_CASE_TIMEOUT:+-e PILOT_CASE_TIMEOUT="$PILOT_CASE_TIMEOUT"} \
    ${PILOT_EVAL_JOBS:+-e PILOT_EVAL_JOBS="$PILOT_EVAL_JOBS"} ${PILOT_EVAL_TOTAL_TIMEOUT:+-e PILOT_EVAL_TOTAL_TIMEOUT="$PILOT_EVAL_TOTAL_TIMEOUT"} \
    "${mounts[@]}" "$IMG_EVAL" "${args[@]}"
}

# Extended differential suite (secondary metric, pre-registered in issue #24). Generated deterministically
# from the pinned Parsedown test data and the vendored CommonMark spec (evaluator/vendor/commonmark-spec,
# CC BY-SA 4.0); the ~450 KB output is not committed, evaluator/cases_ext.sha256 pins its content.
EXT_CASES=$PILOT_DIR/evaluator/cases_ext.json

# gen_ext <out-file>: generate the extended suite from the original PHP in the network-less gen container.
gen_ext() {
  local out=$1 dir; dir=$(dirname "$out"); mkdir -p "$dir"
  local sha; sha=$(grep -o 'PARSEDOWN_SHA=[0-9a-f]*' "$PILOT_DIR/docker/gen.Dockerfile" | head -1 | cut -d= -f2)
  docker run --rm --label "$PILOT_LABEL" --network none --user "$(id -u):$(id -g)" -e PARSEDOWN_SHA="$sha" \
    -v "$PILOT_DIR/evaluator:/evaluator:ro" -v "$dir:/gen" "$IMG_GEN" \
    php /evaluator/generate_ext.php /opt/parsedown/Parsedown.php /evaluator/vendor/commonmark-spec/spec.txt /opt/parsedown/test-data "/gen/$(basename "$out")"
}

# ensure_ext_cases: generate evaluator/cases_ext.json if missing and verify it against the pinned sha256.
ensure_ext_cases() {
  [ -f "$EXT_CASES" ] || gen_ext "$EXT_CASES" >&2 || die "generating the extended suite failed"
  [ "$(sha256sum "$EXT_CASES" | cut -d' ' -f1)" = "$(cut -d' ' -f1 "$PILOT_DIR/evaluator/cases_ext.sha256")" ] \
    || die "evaluator/cases_ext.json does not match the pre-registered evaluator/cases_ext.sha256"
}
