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
    --cpus "$PILOT_EVAL_CPUS" --memory "$PILOT_EVAL_MEMORY" ${PILOT_CASE_TIMEOUT:+-e PILOT_CASE_TIMEOUT="$PILOT_CASE_TIMEOUT"} "${mounts[@]}" "$IMG_EVAL" "${args[@]}"
}
