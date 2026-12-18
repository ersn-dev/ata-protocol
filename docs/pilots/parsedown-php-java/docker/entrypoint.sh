#!/bin/bash
# Ephemeral container setup. HOME is a tmpfs; nothing is written to the host except through the
# explicit /meta, /work and /ata-state mounts. Auth is read from /tmp/host-auth (read-only).
set -euo pipefail
export HOME="${PILOT_HOME:-/tmp/home}"
mkdir -p "$HOME/.omp/agent"
chmod 700 "$HOME"

cred=/tmp/host-auth/credentials.json
if [ -f "$cred" ]; then
  providers="${PILOT_AUTH_PROVIDERS:-anthropic}"
  jq --arg p "$providers" \
    '{version, credentials: [.credentials[] | select(.provider as $x | ($p | split(",") | index($x)))]}' \
    "$cred" > "$HOME/.pilot-credentials.json"
  omp auth import "$HOME/.pilot-credentials.json" > /dev/null
  rm -f "$HOME/.pilot-credentials.json"
fi

if [ "${PILOT_MCP:-0}" = "1" ]; then
  cat > "$HOME/.omp/agent/mcp.json" <<JSON
{"mcpServers": {"ata": {"command": "${PILOT_MCP_COMMAND:-ata-mcp}", "args": ["--project", "${PILOT_MCP_PROJECT:-/work}"]}}}
JSON
fi

exec "$@"
