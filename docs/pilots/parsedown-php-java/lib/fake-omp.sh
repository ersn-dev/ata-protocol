#!/bin/bash
# Stand-in for `omp`, used ONLY by `run.sh --smoke` (mounted over /usr/local/bin/omp) to exercise the
# runner's budget, stall, process-tree, mount and blinding paths without a model call.
# Behavior: FAKE_BEHAVIOR=hang|hang_ignore_term|stall|slow overrides; otherwise per-step (PILOT_STEP).
echo '{"type":"fake_event","step":"'"$PILOT_STEP"'"}'
case "${FAKE_BEHAVIOR:-}" in
  hang)  sleep 1000 & echo $! > /meta/child.pid; sleep 1000; exit 0 ;;
  hang_ignore_term) trap '' TERM; sleep 1000; exit 0 ;;
  stall) sleep 1000; exit 0 ;;
  slow)  sleep "${FAKE_SECS:-30}"; exit 0 ;;
esac
write_java() {
  mkdir -p /work/out
  cat > /work/out/Parsedown.java <<'JAVA'
// Verified with ata_compare via ATA
/* mcp session note */
public class Parsedown {
    private boolean esc;
    public Parsedown setMarkupEscaped(boolean b) { esc = b; return this; } // ata helper
    public String line(String s) { return s; }
    public String text(String s) { return "<p>" + s + "</p>"; }
}
JAVA
  echo "private notes about .ata" > /work/out/NOTES.md
}
case "$PILOT_STEP" in
  arm1)   write_java ;;
  arm2s1) mkdir -p /work/harness /work/.ata /work/out; echo '{}' > /work/harness/ata-tool.json
          echo 'class Oops {}' > /work/out/Oops.java ;;
  arm2s2) write_java
          ( echo x > /work/harness/ata-tool.json ) 2> /meta/harness_write.txt && echo writable > /meta/harness_write.txt || echo readonly > /meta/harness_write.txt ;;
  analyst)
          cat /proc/self/mountinfo > /meta/mountinfo.txt
          ls / > /meta/ls_root.txt
          ( touch /blinded/x ) 2>/dev/null && echo writable > /meta/blinded_write.txt || echo readonly > /meta/blinded_write.txt
          for c in php java javac ata ata-mcp; do command -v "$c"; done > /meta/tools.txt 2>&1
          find / -xdev \( -name Parsedown.php -o -name cases.json -o -name 'run.sh' \) 2>/dev/null > /meta/leaks.txt
          echo "# fake report" > /report/BLIND_REPORT.md ;;
esac
exit 0
