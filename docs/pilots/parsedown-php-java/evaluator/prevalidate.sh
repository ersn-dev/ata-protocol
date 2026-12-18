#!/bin/bash
# Pre-validation of the hidden evaluator (no agents involved).
#   prevalidate.sh            verify the committed cases.json
#   prevalidate.sh --regen    regenerate cases.json and cases_ext.sha256 from the original PHP first
# Checks: cases.json is reproducible and passes 100% against the original Parsedown.php; the evaluator
# rejects planted wrong Java implementations (compile error, wrong HTML, infinite loop, exception,
# non-default package, php shell-out), an empty out/; and accepts a valid two-file Java candidate that
# mentions Parsedown.php in comments and uses reflection.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
PILOT_DIR=$(cd "$here/.." && pwd)
# shellcheck source=../lib/common.sh
. "$PILOT_DIR/lib/common.sh"

regen=0; [ "${1:-}" = "--regen" ] && regen=1
for img in "$IMG_GEN" "$IMG_EVAL"; do
  have_image "$img" || { log "building missing images"; "$PILOT_DIR/run.sh" build gen eval || die "build failed"; break; }
done

tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
check() { # check <label> <0|1 ok>
  if [ "$2" = 0 ]; then log "PASS  $1"; else log "FAIL  $1"; fail=1; fi
}
sha=$(grep -o 'PARSEDOWN_SHA=[0-9a-f]*' "$PILOT_DIR/docker/gen.Dockerfile" | head -1 | cut -d= -f2)

php_run() { # php_run <args...>; evaluator mounted ro, php image has the pinned Parsedown.php
  docker run --rm --label "$PILOT_LABEL" --network none --user "$(id -u):$(id -g)" \
    -e PARSEDOWN_SHA="$sha" -v "$here:/evaluator:ro" -v "$tmp/gen:/gen" "$IMG_GEN" php "$@"
}

mkdir -p "$tmp/gen"
php_run /evaluator/generate_cases.php /evaluator/cases.src.json /opt/parsedown/Parsedown.php /gen/cases.json
check "generate_cases.php runs cleanly (no PHP diagnostics)" $?
if [ $regen = 1 ]; then cp "$tmp/gen/cases.json" "$here/cases.json"; log "cases.json regenerated"; fi
[ -f "$here/cases.json" ] || die "cases.json missing; run with --regen"
cmp -s "$tmp/gen/cases.json" "$here/cases.json"; check "cases.json is byte-identical to a fresh generation" $?
n=$(jq '.cases|length' "$here/cases.json")
[ "$n" -ge 20 ] && [ "$n" -le 30 ]; check "case count $n within 20..30" $?
jq -e '[.cases[] | select((.expected|length) == ([.steps[]|select(.op!="setMarkupEscaped")]|length))] | length == ($n|tonumber)' --arg n "$n" "$here/cases.json" >/dev/null
check "every case has one expected output per text/line step" $?

docker run --rm --label "$PILOT_LABEL" --network none --user "$(id -u):$(id -g)" \
  -v "$here:/evaluator:ro" "$IMG_GEN" php /evaluator/generate_cases.php --verify /evaluator/cases.json /opt/parsedown/Parsedown.php
check "original Parsedown.php passes 100% of cases.json" $?

# extended differential suite (secondary metric): reproducible, pinned by sha256, 100% on the original
gen_ext "$tmp/gen/cases_ext.json" >&2
check "generate_ext.php runs cleanly" $?
ext_sha=$(sha256sum "$tmp/gen/cases_ext.json" | cut -d' ' -f1)
if [ $regen = 1 ]; then echo "$ext_sha  cases_ext.json" > "$here/cases_ext.sha256"; log "cases_ext.sha256 regenerated"; fi
[ "$ext_sha" = "$(cut -d' ' -f1 "$here/cases_ext.sha256" 2>/dev/null)" ]
check "cases_ext.json regenerates to the pinned sha256" $?
cp "$tmp/gen/cases_ext.json" "$here/cases_ext.json"
n_ext=$(jq '.cases|length' "$here/cases_ext.json")
[ "$n_ext" -ge 500 ]; check "extended case count $n_ext >= 500 (dropped: $(jq -c .dropped "$here/cases_ext.json"))" $?
docker run --rm --label "$PILOT_LABEL" --network none --user "$(id -u):$(id -g)" \
  -v "$here:/evaluator:ro" "$IMG_GEN" php /evaluator/generate_cases.php --verify /evaluator/cases_ext.json /opt/parsedown/Parsedown.php
check "original Parsedown.php passes 100% of cases_ext.json" $?

evalcase() { # evalcase <label> <dir> -> sets $accepted, $passed
  local res="$tmp/res-$1"; rm -rf "$res"
  eval_candidate "$2" "$res" >"$tmp/eval-$1.log" 2>&1
  accepted=$(jq -r '.accepted' "$res/eval_result.json" 2>/dev/null || echo error)
  passed=$(jq -r '"\(.passed)/\(.total)"' "$res/eval_result.json" 2>/dev/null || echo error)
}

# planted wrong implementations: all must be rejected
export PILOT_CASE_TIMEOUT=2   # mutants only: keeps the infinite-loop mutant fast
for m in "$here"/mutants/*/; do
  name=$(basename "$m"); evalcase "$name" "$m"
  [ "$accepted" = false ]; check "rejects mutant $name (passed $passed)" $?
done
mkdir -p "$tmp/empty"; evalcase empty "$tmp/empty"
[ "$accepted" = false ]; check "rejects empty out/ (passed $passed)" $?
# the infinite loop must be a timeout/not-pass, never a hang of the evaluator
jq -e '[.cases[]|select(.status=="timeout")]|length>0' "$tmp/res-c_infinite_loop/eval_result.json" >/dev/null
check "infinite loop is recorded as per-case timeout" $?

# positive control: a valid two-file Java candidate backed by a lookup table must reach 100%
mkdir -p "$tmp/pos"
python3 - "$here/cases.json" "$tmp/pos" <<'PY'
import base64, json, sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
rows = {}
for c in doc["cases"]:
    esc, outs, hist = False, iter(c["expected"]), ""
    for s in c["steps"]:
        if s["op"] == "setMarkupEscaped": esc = s["arg"]
        else:
            hist += f'{str(esc).lower()}|{s["op"]}|{s["arg"]}\u0000'
            rows[hist] = next(outs)
b = lambda s: base64.b64encode(s.encode("utf-8")).decode()
entries = ",\n".join(f'        e("{b(k)}", "{b(v)}")' for k, v in rows.items())
open(sys.argv[2] + "/Table.java", "w").write('''import java.nio.charset.StandardCharsets;
import java.util.*;

final class Table {
    private static String d(String s) { return new String(Base64.getDecoder().decode(s), StandardCharsets.UTF_8); }
    private static Map.Entry<String, String> e(String k, String v) { return Map.entry(d(k), d(v)); }
    static final Map<String, String> ROWS = Map.ofEntries(
%s);
}
''' % entries)
open(sys.argv[2] + "/Parsedown.java", "w").write('''// Port of Parsedown.php; /* Parsedown.php */ in comments is not a violation.
public class Parsedown {
    private static final java.lang.reflect.Method UNUSED = null;
    private boolean esc;
    private final StringBuilder hist = new StringBuilder();
    public Parsedown setMarkupEscaped(boolean b) { esc = b; return this; }
    private String go(String op, String s) { hist.append(esc).append('|').append(op).append('|').append(s).append('\\u0000'); return Table.ROWS.get(hist.toString()); }
    public String text(String s) { return go("text", s); }
    public String line(String s) { return go("line", s); }
}
''')
PY
unset PILOT_CASE_TIMEOUT
evalcase positive "$tmp/pos"
[ "$accepted" = true ]; check "accepts valid two-file Java candidate (passed $passed)" $?

[ $fail = 0 ] && log "PREVALIDATION GREEN" || log "PREVALIDATION FAILED (logs in $tmp until exit)"
[ $fail = 0 ] || { cat "$tmp"/eval-*.log | tail -40 >&2; }
exit $fail
