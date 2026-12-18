#!/bin/bash
# Structurally blinded pilot runner (#24): erusev/parsedown PHP -> Java, unassisted Opus vs ATA ad-hoc Opus.
#
#   ./run.sh build [gen eval proxy arm1 analyst arm2 ...]   build the pilot images
#   ./run.sh --smoke            2-3 minute infrastructure check (no migration)
#   ./run.sh --run-blinded      run both arms sequentially, score, write results/blinded/
#   ./run.sh --rescore          re-score the existing run with the current evaluator (before --blind-analyze)
#   ./run.sh --blind-analyze    blind analysis agent -> results/blinded/BLIND_REPORT.md (locked)
#   ./run.sh --unblind          verify the lock, reveal the mapping, write results/summary/
#   ./run.sh --clean            remove pilot containers, networks, images and build cache
#
# Environment: PILOT_BUDGET_SECS (T, default 2400), PILOT_CPUS, PILOT_MEMORY, PILOT_MODEL, PILOT_EFFORT,
# PILOT_STALL_SECS, PILOT_ALLOW_HOSTS, PILOT_SEED, PILOT_AUTH_FILE (omp auth export JSON; default: export now).
set -uo pipefail
PILOT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=lib/common.sh
. "$PILOT_DIR/lib/common.sh"

RESULTS=${PILOT_RESULTS:-$PILOT_DIR/results}
PRIV=$RESULTS/private
BLIND=$RESULTS/blinded
RUN_TAG=$$
NET=pilot-net-$RUN_TAG
PROXY=pilot-proxy-$RUN_TAG
AUTH_DIR=""
NET_UP=0
declare -a CLEANUP_CONTAINERS=()

# ----------------------------------------------------------------------------- housekeeping
cleanup() {
  local c
  for c in "${CLEANUP_CONTAINERS[@]:-}"; do [ -n "$c" ] && docker rm -f "$c" >/dev/null 2>&1; done
  net_down
  [ -n "$AUTH_DIR" ] && rm -rf "$AUTH_DIR"
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT TERM

repo_root() { git -C "$PILOT_DIR" rev-parse --show-toplevel; }

# ----------------------------------------------------------------------------- build
# The legacy docker builder (no buildx) ignores per-Dockerfile ignore files, so every image gets a
# freshly staged minimal build context: nothing else can leak into an image.
stage_context() { # stage_context <image target> -> prints the staged directory
  local t=$1 ctx root; ctx=$(mktemp -d "${TMPDIR:-/tmp}/pilot-ctx.XXXXXX"); root=$(repo_root)
  case $t in
    arm1|analyst) mkdir -p "$ctx/docker"; cp "$PILOT_DIR/docker/entrypoint.sh" "$PILOT_DIR/docker/pilot-omp" "$ctx/docker/" ;;
    proxy) mkdir -p "$ctx/docker"; cp "$PILOT_DIR/docker/proxy.py" "$ctx/docker/" ;;
    gen|eval) ;;
    arm2) (cd "$root" && rsync -a --exclude target --exclude '.git' \
             Cargo.toml Cargo.lock rust-toolchain.toml crates schemas conformance tools "$ctx/" \
           && mkdir -p "$ctx/docs" && cp docs/agents.md "$ctx/docs/agents.md") ;;
  esac
  echo "$ctx"
}

build_one() {
  local t=$1 root ctx; root=$(repo_root)
  local sha dirty
  sha=$(git -C "$root" rev-parse HEAD); dirty=false
  [ -n "$(git -C "$root" status --porcelain --untracked-files=no)" ] && dirty=true
  log "building $t"
  ctx=$(stage_context "$t")
  local df="$PILOT_DIR/docker/$t.Dockerfile" target=() tag
  case $t in
    gen) tag=$IMG_GEN ;; eval) tag=$IMG_EVAL ;; proxy) tag=$IMG_PROXY ;;
    arm1) tag=$IMG_ARM1; df="$PILOT_DIR/docker/arm1.Dockerfile"; target=(--target arm1) ;;
    analyst) tag=$IMG_ANALYST; df="$PILOT_DIR/docker/arm1.Dockerfile"; target=(--target analyst) ;;
    arm2) tag=$IMG_ARM2; have_image "$IMG_ARM1" || build_one arm1 ;;
    *) rm -rf "$ctx"; die "unknown image target: $t" ;;
  esac
  local extra=(); [ "$t" = arm2 ] && extra=(--build-arg "ATA_SHA=$sha" --build-arg "ATA_DIRTY=$dirty")
  DOCKER_BUILDKIT=0 docker build -q --label "$PILOT_LABEL" -f "$df" "${target[@]}" "${extra[@]}" -t "$tag" "$ctx" >/dev/null 2>"$ctx.err"
  local rc=$?
  [ $rc = 0 ] || { grep -v -i -E 'deprecated|buildx|docs.docker.com' "$ctx.err" | tail -30 >&2; rm -rf "$ctx" "$ctx.err"; die "build of $t failed"; }
  rm -rf "$ctx" "$ctx.err"
}
cmd_build() {
  local targets=("$@"); [ ${#targets[@]} -eq 0 ] && targets=(gen eval proxy arm1 analyst arm2)
  local t; for t in "${targets[@]}"; do build_one "$t"; done
  log "images built: ${targets[*]}"
}
ensure_images() { local i t; for t in "$@"; do
  case $t in gen) i=$IMG_GEN;; eval) i=$IMG_EVAL;; proxy) i=$IMG_PROXY;; arm1) i=$IMG_ARM1;; arm2) i=$IMG_ARM2;; analyst) i=$IMG_ANALYST;; esac
  have_image "$i" || build_one "$t"; done; }

# ----------------------------------------------------------------------------- auth and network
prepare_auth() {
  [ -n "$AUTH_DIR" ] && return 0
  AUTH_DIR=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/pilot-auth.XXXXXX"); chmod 700 "$AUTH_DIR"
  local raw="$AUTH_DIR/raw.json"
  if [ -n "${PILOT_AUTH_FILE:-}" ]; then cp "$PILOT_AUTH_FILE" "$raw"; else omp auth export > "$raw" 2>/dev/null; fi
  # Only the providers the pilot needs ever leave the host credential store.
  jq --arg p "${PILOT_AUTH_PROVIDERS:-anthropic}" \
     '{version, credentials: [.credentials[] | select(.provider as $x | ($p | split(",") | index($x)))]}' \
     "$raw" > "$AUTH_DIR/credentials.json" 2>/dev/null
  rm -f "$raw"; chmod 600 "$AUTH_DIR/credentials.json"
  [ "$(jq '.credentials|length' "$AUTH_DIR/credentials.json" 2>/dev/null || echo 0)" -ge 1 ] \
    || die "no usable credentials: log in with omp first or set PILOT_AUTH_FILE (smoke does not skip this check)"
}

net_up() {
  [ $NET_UP = 1 ] && return 0
  ensure_images proxy
  docker rm -f "$PROXY" >/dev/null 2>&1; docker network rm "$NET" >/dev/null 2>&1   # stale leftovers of a crashed earlier call
  docker network create --internal --label "$PILOT_LABEL" "$NET" >/dev/null || die "network create failed"
  NET_UP=1
  docker run -d --rm --name "$PROXY" --label "$PILOT_LABEL" --network "$NET" \
    -e PILOT_ALLOW_HOSTS="$PILOT_ALLOW_HOSTS" "$IMG_PROXY" >/dev/null || die "proxy start failed"
  docker network connect bridge "$PROXY" || die "proxy cannot reach the outside network"
  local i; for i in $(seq 1 30); do docker logs "$PROXY" 2>&1 | grep -q listening && return 0; sleep 0.5; done
  die "proxy did not start"
}
net_down() {
  [ $NET_UP = 1 ] || return 0
  [ -n "${PROXY_LOG_DEST:-}" ] && { mkdir -p "$(dirname "$PROXY_LOG_DEST")"; docker logs "$PROXY" > "$PROXY_LOG_DEST" 2>&1; }
  docker rm -f "$PROXY" >/dev/null 2>&1
  docker network rm "$NET" >/dev/null 2>&1
  NET_UP=0
}

# ----------------------------------------------------------------------------- one agent container
# run_agent <image> <name> <meta_dir> <timeout> <prompt_file> <mcp 0|1> <workdir> [extra docker args...] -- [extra omp args...]
# Sets AGENT_RC to the docker exit code. pilot-omp inside enforces `timeout -k 10 T` on omp itself; the
# outer watchdog only kills a container that hangs past T plus a margin.
run_agent() {
  local image=$1 name=$2 meta=$3 t=$4 prompt=$5 mcp=$6 workdir=$7; shift 7
  local dargs=() oargs=()
  while [ $# -gt 0 ] && [ "$1" != "--" ]; do dargs+=("$1"); shift; done
  [ "${1:-}" = "--" ] && shift
  oargs=("$@")
  mkdir -p "$meta"
  local cname="pilot-$name-$RUN_TAG"; CLEANUP_CONTAINERS+=("$cname")
  local fake=()
  [ -n "${PILOT_FAKE_OMP:-}" ] && fake=(-v "$PILOT_FAKE_OMP:/usr/local/bin/omp:ro" -e "PILOT_STEP=$name" -e "FAKE_BEHAVIOR=${FAKE_BEHAVIOR:-}" -e "FAKE_SECS=${FAKE_SECS:-0}")
  ( sleep $((t + 120)); docker kill "$cname" >/dev/null 2>&1 ) & local wd=$!
  docker run --rm --name "$cname" --label "$PILOT_LABEL" --network "$NET" --user "$(id -u):$(id -g)" \
    --cpus "$PILOT_CPUS" --memory "$PILOT_MEMORY" --pids-limit 2048 \
    --tmpfs /tmp:rw,exec,nosuid,size=2g \
    -e PILOT_MODEL="$PILOT_MODEL" -e PILOT_EFFORT="$PILOT_EFFORT" -e PILOT_MCP="$mcp" \
    -e HTTPS_PROXY="http://$PROXY:3128" -e HTTP_PROXY="http://$PROXY:3128" -e NO_PROXY=localhost,127.0.0.1 \
    -e XDG_DATA_HOME=/ata-state \
    -v "$AUTH_DIR:/tmp/host-auth:ro" -v "$meta:/meta" -v "$prompt:/prompt.txt:ro" \
    -w "$workdir" "${fake[@]}" "${dargs[@]}" \
    "$image" pilot-omp "$t" "$PILOT_STALL_SECS" /prompt.txt "${oargs[@]}"
  AGENT_RC=$?
  # Raw logs hold whatever the agent printed; mask credentials before anything else touches them.
  python3 "$PILOT_DIR/lib/redact.py" "$AUTH_DIR/credentials.json" "$meta/omp.jsonl" "$meta/omp.stderr" \
    || die "log redaction failed for $name; refusing to keep unredacted logs"
  pkill -P "$wd" 2>/dev/null; kill "$wd" 2>/dev/null; wait "$wd" 2>/dev/null
  # container removed with --rm; drop from the cleanup list
  return 0
}

timing_field() { jq -r ".$2" "$1/timing.json" 2>/dev/null || echo unavailable; }

# seed_work <dir>: identical clean starting point for every arm (pinned Parsedown.php + license only).
seed_work() {
  local d=$1; mkdir -p "$d/out"
  docker run --rm --entrypoint cat "$IMG_ARM1" /opt/seed/Parsedown.php > "$d/Parsedown.php" || die "seed failed"
  docker run --rm --entrypoint cat "$IMG_ARM1" /opt/seed/LICENSE > "$d/LICENSE" || die "seed failed"
}

# step2_budget <T> <t_step1>: remaining integer seconds, or "exhausted" when no positive budget is left.
step2_budget() {
  awk -v t="$1" -v t1="$2" 'BEGIN { r = t - t1; if (t1 == "" || r < 1) print "exhausted"; else printf "%d\n", r }'
}

tree_hash() { # tree_hash <dir>: stable digest of a directory tree ("absent" if missing)
  [ -d "$1" ] || { echo absent; return; }
  (cd "$1" && find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
}

# ----------------------------------------------------------------------------- arms
run_arm1() {
  local d=$1
  log "Arm 1 (unassisted): budget ${PILOT_BUDGET_SECS}s"
  seed_work "$d/work"
  run_agent "$IMG_ARM1" arm1 "$d/meta" "$PILOT_BUDGET_SECS" "$PILOT_DIR/prompts/migration.txt" 0 /work \
    -v "$d/work:/work" || true
  jq -n --arg s "$(classify "$d/meta")" '{status:$s, steps:["arm1"]}' > "$d/status.json"
}

classify() { # classify <meta_dir> -> completed|timed_out|stalled|failed_exit|unavailable
  local m=$1
  [ -f "$m/timing.json" ] || { echo unavailable; return; }
  if [ "$(jq -r .timed_out "$m/timing.json")" = true ]; then echo timed_out
  elif [ "$(jq -r .stalled "$m/timing.json")" = true ]; then echo stalled
  elif [ "$(jq -r .exit_code "$m/timing.json")" != 0 ]; then echo failed_exit
  else echo completed; fi
}

run_arm2() {
  local d=$1 t=$PILOT_BUDGET_SECS
  log "Arm 2 (ATA ad-hoc), step 1: budget ${t}s"
  seed_work "$d/work"; mkdir -p "$d/ata-state"
  run_agent "$IMG_ARM2" arm2s1 "$d/step1" "$t" "$PILOT_DIR/prompts/step1.txt" 0 /work \
    -v "$d/work:/work" -v "$d/ata-state:/ata-state" || true
  local s1_status; s1_status=$(classify "$d/step1")
  local t1; t1=$(timing_field "$d/step1" duration_secs)
  local harness_hash; harness_hash=$(tree_hash "$d/work/harness")
  local setup_ok=false; [ -d "$d/work/.ata" ] && [ "$harness_hash" != absent ] && setup_ok=true
  local step1_out_files; step1_out_files=$(find "$d/work/out" -type f 2>/dev/null | wc -l)
  [ "$step1_out_files" -gt 0 ] && find "$d/work/out" -type f -delete   # step 1 must not write the target

  local budget; budget=$(step2_budget "$t" "$t1")
  local s2_status="skipped" overall="" tampered=false t2=unavailable
  if [ "$budget" = exhausted ]; then
    overall=step1_exhausted_budget
    log "Arm 2: step 1 used ${t1}s >= T; step 2 not run (step1_exhausted_budget)"
  else
    log "Arm 2, step 2: budget ${budget}s (T - t_step1)"
    local mounts=(-v "$d/work:/work" -v "$d/ata-state:/ata-state")
    [ "$harness_hash" != absent ] && mounts+=(-v "$d/work/harness:/work/harness:ro")
    run_agent "$IMG_ARM2" arm2s2 "$d/step2" "$budget" "$d/step2_prompt.txt" 1 /work "${mounts[@]}" || true
    s2_status=$(classify "$d/step2"); t2=$(timing_field "$d/step2" duration_secs)
    [ "$(tree_hash "$d/work/harness")" != "$harness_hash" ] && tampered=true
    overall=$s2_status
  fi
  jq -n --arg overall "$overall" --arg s1 "$s1_status" --arg s2 "$s2_status" --arg t1 "$t1" --arg t2 "$t2" \
    --argjson setup_ok "$setup_ok" --argjson tampered "$tampered" --argjson s1out "$step1_out_files" \
    --arg hh "$harness_hash" \
    '{status:$overall, step1_status:$s1, step2_status:$s2, step1_secs:$t1, step2_secs:$t2,
      setup_ok:$setup_ok, harness_tampered:$tampered, step1_out_files_removed:$s1out, harness_hash:$hh}' > "$d/status.json"
}

# ----------------------------------------------------------------------------- scoring and blinding
score_and_blind() { # score_and_blind <label A|B> <arm dir> <arm name>
  local label=$1 d=$2 arm=$3
  local raw="$d/cand_raw" clean="$d/cand_clean"
  rm -rf "$raw" "$clean" "$d/eval_raw" "$d/eval_clean"; mkdir -p "$raw"
  find "$d/work/out" -maxdepth 1 -name '*.java' -type f -exec cp {} "$raw/" \; 2>/dev/null
  eval_candidate "$raw" "$d/eval_raw" > "$d/eval_raw.log" 2>&1 || log "evaluator error for $arm (see $d/eval_raw.log)"
  python3 "$PILOT_DIR/lib/blind.py" sanitize "$raw" "$clean" > "$d/sanitize.json" || die "sanitize failed for $arm"
  eval_candidate "$clean" "$d/eval_clean" > "$d/eval_clean.log" 2>&1 || log "evaluator error (sanitized) for $arm"
  local pr pc
  pr=$(jq -r '"\(.passed)/\(.total) compile=\(.compile_ok) viol=\(.violations|length)"' "$d/eval_raw/eval_result.json" 2>/dev/null || echo error)
  pc=$(jq -r '"\(.passed)/\(.total) compile=\(.compile_ok) viol=\(.violations|length)"' "$d/eval_clean/eval_result.json" 2>/dev/null || echo error)
  [ "$pr" = "$pc" ] || die "sanitizing changed the score for $arm ($pr -> $pc); aborting before unblinding is possible"
  log "$arm scored: $pr"
  python3 "$PILOT_DIR/lib/blind.py" publish "$label" "$d" "$BLIND" || die "publishing blinded results failed for $arm"
  # Secondary metric: the extended differential suite on the sanitized candidate.
  PILOT_EVAL_JOBS=${PILOT_EVAL_JOBS:-$PILOT_EVAL_CPUS} PILOT_EVAL_TOTAL_TIMEOUT=${PILOT_EVAL_TOTAL_TIMEOUT:-3600} \
    eval_candidate "$clean" "$d/eval_ext" "$EXT_CASES" > "$d/eval_ext.log" 2>&1 || log "extended evaluator error for $arm (see $d/eval_ext.log)"
  [ -f "$d/eval_ext/eval_result.json" ] || die "extended evaluation produced no result for $arm"
  cp "$d/eval_ext/eval_result.json" "$BLIND/candidate_$label/eval_ext_result.json"
  cp "$d/eval_ext/eval_report.txt" "$BLIND/candidate_$label/eval_ext_report.txt"
  log "$arm extended suite: $(jq -r '"\(.passed)/\(.total)"' "$d/eval_ext/eval_result.json")"
}

score_all() { # score both arms of run1 into results/blinded/ and check the blinded tree
  local run="$PRIV/runs/run1" label arm
  for label in A B; do
    arm=$(jq -r ".$label" "$PRIV/unblind_map.json")
    score_and_blind "$label" "$run/$arm" "$arm"
  done
  python3 "$PILOT_DIR/lib/blind.py" check "$BLIND" || die "blinded tree failed the allowlist/hint check"
}

# ----------------------------------------------------------------------------- modes
cmd_run_blinded() {
  [ -e "$BLIND/candidate_A" ] && [ "${PILOT_FORCE:-0}" != 1 ] && die "results/blinded already populated (PILOT_FORCE=1 to overwrite)"
  ensure_images arm1 arm2 eval gen proxy
  [ -f "$PILOT_DIR/evaluator/cases.json" ] || die "evaluator/cases.json missing; run evaluator/prevalidate.sh --regen"
  ensure_ext_cases
  prepare_auth
  local run="$PRIV/runs/run1"; rm -rf "$run" "$BLIND"; mkdir -p "$run" "$BLIND"
  python3 "$PILOT_DIR/lib/blind.py" assign "${PILOT_SEED:-}" > "$PRIV/unblind_map.json" || die "assignment failed"
  jq -n --arg model "$PILOT_MODEL" --arg effort "$PILOT_EFFORT" --argjson t "$PILOT_BUDGET_SECS" \
    --arg cpus "$PILOT_CPUS" --arg mem "$PILOT_MEMORY" --arg stall "$PILOT_STALL_SECS" --arg hosts "$PILOT_ALLOW_HOSTS" \
    '{model:$model, effort:$effort, budget_secs:$t, cpus:$cpus, memory:$mem, stall_secs:$stall, allow_hosts:$hosts}' > "$PRIV/config.json"
  { cat "$PILOT_DIR/prompts/migration.txt"; printf '\n\n'; cat "$PILOT_DIR/prompts/step2_suffix.txt"; } > "$run/arm2_step2_prompt.txt"
  mkdir -p "$run/arm2"; cp "$run/arm2_step2_prompt.txt" "$run/arm2/step2_prompt.txt"
  net_up; PROXY_LOG_DEST="$PRIV/proxy.log"
  local order; order=$(jq -r '.order[]' "$PRIV/unblind_map.json")
  local arm
  for arm in $order; do
    case $arm in
      arm1) run_arm1 "$run/arm1" ;;
      arm2) run_arm2 "$run/arm2" ;;
    esac
  done
  net_down
  score_all
  log "run-blinded done. Next: ./run.sh --blind-analyze"
}

cmd_rescore() {
  [ -f "$PRIV/unblind_map.json" ] && [ -d "$PRIV/runs/run1" ] || die "no run to re-score; run --run-blinded first"
  [ -e "$BLIND/BLIND_REPORT.md" ] && die "BLIND_REPORT.md exists; re-scoring after the blind analysis is not allowed"
  ensure_images eval gen
  ensure_ext_cases
  score_all
  log "rescore done. Next: ./run.sh --blind-analyze"
}

cmd_blind_analyze() {
  [ -d "$BLIND/candidate_A" ] && [ -d "$BLIND/candidate_B" ] || die "run --run-blinded first"
  [ -e "$BLIND/BLIND_REPORT.md" ] && die "BLIND_REPORT.md already exists and is locked"
  ensure_images analyst proxy
  prepare_auth
  local a="$PRIV/analyst"; rm -rf "$a"; mkdir -p "$a"
  # Neutral staging directory: bind-mount source paths are visible inside the container (mountinfo), so the
  # analyst's writable directories must not live under results/private.
  local io; io=$(mktemp -d "${TMPDIR:-/tmp}/pilot-analyst.XXXXXX"); mkdir -p "$io/report" "$io/meta"
  net_up; PROXY_LOG_DEST="$a/proxy.log"
  log "blind analysis: mounting only results/blinded (read-only)"
  run_agent "$IMG_ANALYST" analyst "$io/meta" "${PILOT_ANALYST_SECS:-1500}" "$PILOT_DIR/prompts/analyst.txt" 0 /blinded \
    -v "$BLIND:/blinded:ro" -v "$io/report:/report" || true
  net_down
  mkdir -p "$a/report" "$a/meta"; cp -a "$io/report/." "$a/report/"; cp -a "$io/meta/." "$a/meta/"; rm -rf "$io"
  [ -s "$a/report/BLIND_REPORT.md" ] || die "analyst did not write BLIND_REPORT.md (see $a/meta)"
  [ "$(ls -A "$a/report" | wc -l)" = 1 ] || die "analyst report directory has unexpected files"
  cp "$a/report/BLIND_REPORT.md" "$BLIND/BLIND_REPORT.md"
  (cd "$BLIND" && sha256sum BLIND_REPORT.md) > "$PRIV/blind_report.sha256"
  chmod a-w "$BLIND/BLIND_REPORT.md"
  log "BLIND_REPORT.md written and locked ($(cut -c1-16 "$PRIV/blind_report.sha256")...). Next: ./run.sh --unblind"
}

cmd_unblind() {
  [ -f "$BLIND/BLIND_REPORT.md" ] && [ -f "$PRIV/blind_report.sha256" ] || die "no locked BLIND_REPORT.md; run --blind-analyze first"
  (cd "$BLIND" && sha256sum -c "$PRIV/blind_report.sha256" >/dev/null 2>&1) || die "BLIND_REPORT.md changed after locking; refusing to unblind"
  python3 "$PILOT_DIR/lib/unblind.py" "$RESULTS" || die "unblind failed"
  log "wrote $RESULTS/summary/ (SUMMARY.md, FRICTION_LOG.md, README_SHOWCASE.md)"
}

cmd_clean() {
  log "removing pilot containers, networks and images (label $PILOT_LABEL)"
  local ids
  ids=$(docker ps -aq --filter "label=$PILOT_LABEL"); [ -n "$ids" ] && docker rm -f $ids >/dev/null
  ids=$(docker network ls -q --filter "label=$PILOT_LABEL"); [ -n "$ids" ] && docker network rm $ids >/dev/null
  ids=$(docker image ls -q --filter "label=$PILOT_LABEL" | sort -u)
  [ -n "$ids" ] && docker image rm -f $ids >/dev/null
  local i; for i in "$IMG_ARM1" "$IMG_ARM2" "$IMG_GEN" "$IMG_EVAL" "$IMG_PROXY" "$IMG_ANALYST"; do docker image rm -f "$i" >/dev/null 2>&1; done
  if [ "${PILOT_CLEAN_BUILD_CACHE:-1}" = 1 ]; then
    log "pruning unused docker build cache (engine-wide; PILOT_CLEAN_BUILD_CACHE=0 to skip)"
    docker builder prune -f >/dev/null
  fi
  log "clean. Left on disk: results/ and docs only"
}

# ----------------------------------------------------------------------------- smoke
source "$PILOT_DIR/lib/smoke.sh"

main() {
  case "${1:-}" in
    build) shift; cmd_build "$@" ;;
    --smoke) cmd_smoke ;;
    --run-blinded) cmd_run_blinded ;;
    --rescore) cmd_rescore ;;
    --blind-analyze) cmd_blind_analyze ;;
    --unblind) cmd_unblind ;;
    --clean) cmd_clean ;;
    *) sed -n 2,14p "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
  esac
}
[ "${PILOT_SOURCE_ONLY:-0}" = 1 ] || main "$@"
