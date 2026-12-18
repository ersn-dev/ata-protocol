# shellcheck shell=bash
# `run.sh --smoke`: 2-3 minute infrastructure check. Sourced by run.sh (uses its helpers).
# No Parsedown migration happens. Exactly one cheap model call (MCP load) is made; the budget, stall,
# process-tree, mount and blinding paths are exercised with a stand-in for omp (lib/fake-omp.sh).

SMOKE_FAIL=0
ok()  { log "PASS  $*"; }
bad() { log "FAIL  $*"; SMOKE_FAIL=1; }
chk() { local l=$1; shift; if "$@" >/dev/null 2>&1; then ok "$l"; else bad "$l"; fi; }
chkx() { if eval "$2" >/dev/null 2>&1; then ok "$1"; else bad "$1"; fi; } # evaluated in this shell

# sr <image> [docker args...] -- <command...>: throwaway container on the internal network, via the entrypoint.
sr() {
  local image=$1; shift; local d=()
  while [ $# -gt 0 ] && [ "$1" != "--" ]; do d+=("$1"); shift; done; shift
  docker run --rm --label "$PILOT_LABEL" --network "$NET" --user "$(id -u):$(id -g)" \
    --tmpfs /tmp:rw,exec,nosuid,size=256m "${d[@]}" "$image" "$@"
}
srb() { local image=$1; shift; sr "$image" -- bash -c "$@"; } # srb <image> '<script>'

cmd_smoke() {
  local t0=$SECONDS
  ensure_images gen eval proxy arm1 arm2 analyst
  prepare_auth
  net_up
  PROXY_LOG_DEST="$PRIV/smoke_proxy.log"
  [ -f "$PILOT_DIR/evaluator/cases.json" ] || bad "evaluator/cases.json missing (run evaluator/prevalidate.sh --regen)"

  log "== toolchain and image contents"
  local img name
  for name in arm1 arm2; do
    img=$IMG_ARM1; [ $name = arm2 ] && img=$IMG_ARM2
    chk "$name: php, javac, java, omp, jq on PATH" srb "$img" 'for c in php javac java omp jq; do command -v $c || exit 1; done'
    chk "$name: Parsedown.php seed is the pinned 1995-line file, no upstream test/" srb "$img" \
      '[ "$(wc -l < /opt/seed/Parsedown.php)" = 1995 ] && [ "$(ls /opt/seed | sort | tr "\n" " ")" = "LICENSE Parsedown.php " ]'
    chk "$name: no evaluator files or cases anywhere in the image" srb "$img" \
      '[ -z "$(find / -xdev \( -name cases.json -o -name "EvalRunner*" -o -name "evaluator*" -o -name "generate_cases.php" -o -name "prevalidate.sh" \) 2>/dev/null)" ]'
    chk "$name: no rust toolchain or ata sources" srb "$img" '! command -v cargo && ! command -v rustc && [ ! -e /src ]'
    chk "$name: no credentials baked into the image" srb "$img" '[ "$(omp auth export | jq ".credentials|length")" = 0 ]'
  done
  chk "arm1: ata and ata-mcp absent, no ATA docs" srb "$IMG_ARM1" '! command -v ata && ! command -v ata-mcp && [ ! -e /opt/ata-docs ]'
  chk "arm2: ata, ata-mcp and the two official docs present" srb "$IMG_ARM2" \
    'ata --version && ata-mcp --version && [ -s /opt/ata-docs/agents.md ] && [ -s /opt/ata-docs/tools-README.md ]'
  chk "eval: no php, no omp" sr "$IMG_EVAL" -- bash -c '! command -v php && ! command -v omp'
  chk "analyst: no php/java/ata and no Parsedown.php" srb "$IMG_ANALYST" \
    '! command -v php && ! command -v java && ! command -v ata && [ -z "$(find / -xdev -name Parsedown.php 2>/dev/null)" ]'
  log "versions: $(srb "$IMG_ARM2" 'php -v | head -1; java -version 2>&1 | head -1; omp --version; ata --version' 2>&1 | tr '\n' ';')"

  log "== ephemeral auth copy (two consecutive containers; host untouched)"
  local before after n
  before=$(tree_hash "$AUTH_DIR"); local mt; mt=$(stat -c %Y "$AUTH_DIR/credentials.json")
  for n in 1 2; do
    chk "container $n imports credentials, cannot write the mount, leaves no copy in HOME" sr "$IMG_ARM1" \
      -v "$AUTH_DIR:/tmp/host-auth:ro" -- bash -c \
      '[ "$(omp auth export | jq ".credentials|length")" -ge 1 ] && ! touch /tmp/host-auth/x 2>/dev/null && [ ! -e "$HOME/.pilot-credentials.json" ]'
  done
  after=$(tree_hash "$AUTH_DIR")
  [ "$before" = "$after" ] && [ "$mt" = "$(stat -c %Y "$AUTH_DIR/credentials.json")" ] && ok "host auth directory unchanged" || bad "host auth directory changed"

  log "== network allowlist"
  chk "proxy denies github.com" srb "$IMG_ARM1" \
    "exec 3<>/dev/tcp/$PROXY/3128; printf 'CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n' >&3; head -1 <&3 | grep -q 403"
  chk "proxy allows api.anthropic.com" srb "$IMG_ARM1" \
    "exec 3<>/dev/tcp/$PROXY/3128; printf 'CONNECT api.anthropic.com:443 HTTP/1.1\r\nHost: api.anthropic.com:443\r\n\r\n' >&3; head -1 <&3 | grep -q ' 200 '"
  chk "no direct route out of the internal network" srb "$IMG_ARM1" '! timeout 5 bash -c "exec 3<>/dev/tcp/1.1.1.1/443"'

  log "== budget, stall and process-tree handling (stand-in omp)"
  local fake="$PILOT_DIR/lib/fake-omp.sh" sd; sd=$(mktemp -d); echo "p" > "$sd/p.txt"
  mkdir -p "$sd/m1" "$sd/m2" "$sd/m3"
  sr "$IMG_ARM1" -v "$fake:/usr/local/bin/omp:ro" -v "$sd/m1:/meta" -v "$sd/p.txt:/p.txt:ro" \
    -e PILOT_MODEL=x -e PILOT_EFFORT=x -e PILOT_STEP=smoke -e FAKE_BEHAVIOR=hang -- \
    bash -c 'pilot-omp 6 600 /p.txt; if kill -0 "$(cat /meta/child.pid)" 2>/dev/null; then echo ALIVE > /meta/after.txt; else echo DEAD > /meta/after.txt; fi' >/dev/null 2>&1
  chkx "hard timeout fires and kills the whole process tree" "[ \"\$(jq -r .timed_out $sd/m1/timing.json)\" = true ] && [ \"\$(cat $sd/m1/after.txt)\" = DEAD ] && [ \"\$(jq '.duration_secs < 30' $sd/m1/timing.json)\" = true ]"
  sr "$IMG_ARM1" -v "$fake:/usr/local/bin/omp:ro" -v "$sd/m2:/meta" -v "$sd/p.txt:/p.txt:ro" \
    -e PILOT_MODEL=x -e PILOT_EFFORT=x -e PILOT_STEP=smoke -e FAKE_BEHAVIOR=stall -- pilot-omp 120 6 /p.txt >/dev/null 2>&1
  chkx "no-output stall is detected and recorded as stalled" "[ \"\$(jq -r .stalled $sd/m2/timing.json)\" = true ] && [ \"\$(jq -r .timed_out $sd/m2/timing.json)\" = false ]"
  sr "$IMG_ARM1" -v "$fake:/usr/local/bin/omp:ro" -v "$sd/m3:/meta" -v "$sd/p.txt:/p.txt:ro" \
    -e PILOT_MODEL=x -e PILOT_EFFORT=x -e PILOT_STEP=smoke -e FAKE_BEHAVIOR=hang_ignore_term -- pilot-omp 4 600 /p.txt >/dev/null 2>&1
  chkx "a timeout that needs the KILL escalation is still recorded as timed out" "[ \"\$(jq -r .exit_code $sd/m3/timing.json)\" = 137 ] && [ \"\$(jq -r .timed_out $sd/m3/timing.json)\" = true ]"
  [ "$(step2_budget 2400 100.4)" = 2299 ] && [ "$(step2_budget 2400 2400.3)" = exhausted ] && [ "$(step2_budget 2400 2400)" = exhausted ] \
    && [ "$(step2_budget 2400 2399.5)" = exhausted ] && ok "step2_budget arithmetic" || bad "step2_budget arithmetic"
  rm -rf "$sd"

  log "== MCP tool loading (offline) and the one live model call"
  local ws; ws=$(mktemp -d)
  chk "omp loads ata-mcp tools (ata_context, ata_compare, ata_gate, ata_record)" sr "$IMG_ARM2" -v "$ws:/work" -w /work -e PILOT_MCP=1 -- \
    bash -c 'omp render-system 2>&1 | tee /tmp/sys.txt | grep -q ata_compare && grep -q ata_gate /tmp/sys.txt && grep -q ata_context /tmp/sys.txt && grep -q ata_record /tmp/sys.txt'
  chkx "negative control: a broken MCP command loads no ata tools" "! docker run --rm --network $NET --user $(id -u):$(id -g) --tmpfs /tmp:rw,exec,size=256m -v $ws:/work -w /work -e PILOT_MCP=1 -e PILOT_MCP_COMMAND=ata-mcp-missing $IMG_ARM2 omp render-system 2>&1 | grep -q ata_compare"
  local lm="$PRIV/smoke/live"; rm -rf "$lm"; mkdir -p "$lm" "$ws/.xdg"
  printf '%s\n' 'Call the ata MCP tool `ata_status` exactly once. Then reply with the single word DONE and stop. Do nothing else.' > "$PRIV/smoke/prompt.txt"
  run_agent "$IMG_ARM2" smokelive "$lm" "${PILOT_SMOKE_SECS:-170}" "$PRIV/smoke/prompt.txt" 1 /work -v "$ws:/work" -v "$ws/.xdg:/ata-state" || true
  chkx "live headless omp -p --mode json session connected to ata-mcp, called a tool, and exited on its own" "[ \"\$(classify $lm)\" = completed ] && grep -q ata_status $lm/omp.jsonl && grep -q DONE $lm/omp.jsonl"
  chkx "raw logs of the live session hold none of the credential values" \
    "! grep -q -F -f <(jq -r '.credentials[].credential | .. | strings | select(length >= 8)' $AUTH_DIR/credentials.json) $lm/omp.jsonl $lm/omp.stderr"
  log "live session: $(jq -c '{duration_secs,exit_code,timed_out,stalled}' "$lm/timing.json" 2>/dev/null)"
  rm -rf "$ws"

  log "== log redaction"
  local rd; rd=$(mktemp -d)
  printf '%s\n' '{"version":1,"credentials":[{"provider":"anthropic","credential":{"type":"oauth","access":"ACCESSliteral0123456789","refresh":"REFRESHliteral0123456789","email":"someone@example.org"}}]}' > "$rd/cred.json"
  printf '%s\n' '{"type":"x","text":"key sk-ant-oat01-AbCdEf0123456789-xyz and ACCESSliteral0123456789"}' \
    '{"headers":{"Authorization":"Bearer abcdef0123456789abcdef","x":"ok"},"refresh":"zzzzzzzzzz"}' \
    '{"usage":{"input":4,"totalTokens":14831},"note":"mail someone@example.org jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcDEF123_-"}' > "$rd/log.jsonl"
  python3 "$PILOT_DIR/lib/redact.py" "$rd/cred.json" "$rd/log.jsonl"
  chkx "redaction removes tokens, literals, bearer headers, secret members and JWTs" \
    "! grep -q -E 'sk-ant-|ACCESSliteral|REFRESHliteral|abcdef0123456789abcdef|zzzzzzzzzz|someone@example|eyJhbGci' $rd/log.jsonl"
  chkx "redacted log is still valid JSON lines and token counters survive" \
    "jq -e . $rd/log.jsonl >/dev/null && [ \"\$(jq -r '.usage.totalTokens // empty' $rd/log.jsonl)\" = 14831 ]"
  rm -rf "$rd"

  log "== runner pipeline with the stand-in omp (scratch results dir)"
  local scratch; scratch=$(mktemp -d)
  export PILOT_FAKE_OMP="$fake"
  ( RESULTS=$scratch; PRIV=$scratch/private; BLIND=$scratch/blinded; PILOT_BUDGET_SECS=120; PILOT_SEED=7
    mkdir -p "$PRIV"; cmd_run_blinded ) >"$scratch/run.log" 2>&1
  NET_UP=0; net_up   # the pipeline run tore its network down
  local A B pa pb
  A=$(jq -r .A "$scratch/private/unblind_map.json" 2>/dev/null); B=$(jq -r .B "$scratch/private/unblind_map.json" 2>/dev/null)
  chk "pipeline produced candidate_A and candidate_B" test -d "$scratch/blinded/candidate_A" -a -d "$scratch/blinded/candidate_B"
  chk "blinded tree passes the allowlist and tool-hint check (NOTES.md, Oops.java, .ata, comments removed)" python3 "$PILOT_DIR/lib/blind.py" check "$scratch/blinded"
  chkx "hint comments were stripped and counted" "jq -e '.sanitizer.comments_stripped >= 3' $scratch/blinded/candidate_A/metrics.json $scratch/blinded/candidate_B/metrics.json"
  chkx "metrics.json has one schema for both arms" "[ \"\$(jq -c 'keys' $scratch/blinded/candidate_A/metrics.json)\" = \"\$(jq -c 'keys' $scratch/blinded/candidate_B/metrics.json)\" ]"
  chkx "step 1 output in out/ was discarded; step 2 could not write the harness" "jq -e '.step1_out_files_removed == 1 and .setup_ok == true and .harness_tampered == false' $scratch/private/runs/run1/arm2/status.json && [ \"\$(cat $scratch/private/runs/run1/arm2/step2/harness_write.txt)\" = readonly ]"
  chkx "private results stay out of results/blinded" "! find $scratch/blinded -name 'unblind_map.json' -o -name 'omp.jsonl' | grep -q ."

  log "== blind analyst isolation (stand-in omp, real mounts)"
  ( RESULTS=$scratch; PRIV=$scratch/private; BLIND=$scratch/blinded; cmd_blind_analyze ) >"$scratch/analyze.log" 2>&1
  NET_UP=0; net_up
  local am="$scratch/private/analyst/meta"
  chkx "report written, locked read-only, hash recorded" "[ -f $scratch/blinded/BLIND_REPORT.md ] && [ ! -w $scratch/blinded/BLIND_REPORT.md ] && [ -s $scratch/private/blind_report.sha256 ]"
  chkx "analyst sees only /blinded (ro), /report, /meta, auth, tmpfs — no run.sh, evaluator, private, php, original source" "[ \"\$(cat $am/blinded_write.txt)\" = readonly ] && [ ! -s $am/leaks.txt ] && ! grep -q . $am/tools.txt \
     && ! awk '{print \$5}' $am/mountinfo.txt | grep -E '^/(home|workspace|repo|private|evaluator|results|opt/seed)(/|\$)' | grep -q . \
     && ! grep -q -E '^(private|evaluator|results|repo)$' $am/ls_root.txt"
  chkx "unblind refuses when the locked report was modified" "chmod u+w $scratch/blinded/BLIND_REPORT.md; echo tamper >> $scratch/blinded/BLIND_REPORT.md; ! (cd $scratch/blinded && sha256sum -c $scratch/private/blind_report.sha256 >/dev/null 2>&1)"

  log "== step1_exhausted_budget path (stand-in omp, T=10s)"
  local xd="$scratch/x/arm2"; mkdir -p "$xd"
  ( PILOT_BUDGET_SECS=10; PILOT_STALL_SECS=300; FAKE_BEHAVIOR=slow; FAKE_SECS=60; export FAKE_BEHAVIOR FAKE_SECS
    run_arm2 "$xd" ) >"$scratch/x/run.log" 2>&1
  chkx "arm 2 recorded step1_exhausted_budget and never started step 2" \
    "[ \"\$(jq -r .status $xd/status.json)\" = step1_exhausted_budget ] && [ ! -d $xd/step2 ] && [ \"\$(jq -r .step2_status $xd/status.json)\" = skipped ]"
  chkx "step1_exhausted_budget is published as timed_out, never as itself" \
    "python3 -c \"import sys; sys.path.insert(0,'$PILOT_DIR/lib'); import blind; sys.exit(0 if blind.BLINDED_STATUS['step1_exhausted_budget']=='timed_out' else 1)\""
  unset PILOT_FAKE_OMP FAKE_BEHAVIOR FAKE_SECS
  rm -rf "$scratch"

  log "== repository hygiene"
  local root; root=$(repo_root)
  chk "results/private is git-ignored" git -C "$root" check-ignore -q "$PILOT_DIR/results/private/x"
  chkx "none of the real credential values appears in any tracked file" \
    "! git -C $root grep -q -I -F -f <(jq -r '.credentials[].credential | .. | strings | select(length >= 8)' $AUTH_DIR/credentials.json) -- ${PILOT_DIR#$root/}"
  chkx "no local paths or token-shaped strings in tracked pilot files" \
    "! git -C $root grep -q -I -E '(/home/[a-z]+/|/Users/[A-Za-z]+/|~/ata|sk-ant-[A-Za-z0-9_-]{30,})' -- ${PILOT_DIR#$root/} ':(exclude)${PILOT_DIR#$root/}/lib/smoke.sh'"
  chkx "nothing under results/private is tracked" "[ -z \"\$(git -C $root ls-files -- ${PILOT_DIR#$root/}/results/private)\" ]"

  net_down
  log "smoke finished in $((SECONDS - t0))s"
  if [ $SMOKE_FAIL = 0 ]; then log "SMOKE GREEN"; return 0; else log "SMOKE FAILED"; return 1; fi
}
