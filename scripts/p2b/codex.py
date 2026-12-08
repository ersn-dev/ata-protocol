"""Pinned Codex launcher and H10 receipt reader using ChatGPT login (no API key)."""

import json
import os
from pathlib import Path
import re
import shutil
from uuid import UUID

from launch import Blocked, launcher

VERSION = "0.174.0"
TOOL_NAME = "ata_context"
SERVER = "fixture"
ROLLOUT = "codex-rollout.jsonl"
HEADER = re.compile(r"\AWall time: \d+\.\d+ seconds\nOutput:\n")


def auth_binds():
    configured = os.environ.get("ATA_P2B_CODEX_HOME", os.environ.get("CODEX_HOME"))
    directory = Path(configured) if configured else Path.home() / ".codex"
    auth = directory.absolute() / "auth.json"
    if not auth.is_file():
        raise Blocked("No file-backed Codex login; sign in with ChatGPT in a Codex profile")
    return [auth]


def auth_environment():
    return {"ATA_P2B_CODEX_HOME": str(auth_binds()[0].parent)}


def configure(request, model, home, credential_names):
    # Only the auth file is visible from the original profile. Config and history are scratch.
    codex_home = home / ".codex"
    codex_home.mkdir(mode=0o700, exist_ok=True)
    auth_link = codex_home / "auth.json"
    if not auth_link.exists():
        auth_link.symlink_to(auth_binds()[0])
    server = request.servers(credential_names)["mcpServers"][SERVER]
    env = ",".join(f"{json.dumps(key)}={json.dumps(value)}" for key, value in server["env"].items())
    mcp = (f"{{{SERVER}={{command={json.dumps(server['command'])},"
           f"args={json.dumps(server['args'])},cwd={json.dumps(str(request.root))},"
           f"env={{{env}}},required=true,enabled_tools=[{json.dumps(TOOL_NAME)}],"
           f"tools={{{TOOL_NAME}={{approval_mode=\"approve\"}}}}}}}}")
    argv = [
        "exec", "--json", "--skip-git-repo-check", "--ignore-user-config", "--ignore-rules",
        "--sandbox", "read-only", "--disable", "shell_tool", "--disable", "hooks", "--model", model,
        "-c", 'approval_policy="never"', "-c", 'cli_auth_credentials_store="file"',
        "-c", 'forced_login_method="chatgpt"', "-c", 'web_search="disabled"',
        "-c", f"mcp_servers={mcp}", "--", request.instruction,
    ]
    return argv, {}, {"CODEX_HOME": str(codex_home)}


def terminal_status(event):
    return {"turn.completed": True, "turn.failed": False}.get(event.get("type"))


def _mcp_text(block):
    if isinstance(block, dict) and block.get("type") == "text" and isinstance(block.get("text"), str):
        return block["text"]
    return None


def parse_event(stream, event, index):
    kind = event.get("type")
    item = event.get("item")
    if not isinstance(item, dict) or item.get("type") != "mcp_tool_call":
        return
    if item.get("server") != SERVER or item.get("tool") != TOOL_NAME:
        return
    call_id = item.get("id")
    if not isinstance(call_id, str) or not call_id:
        return
    if kind == "item.started" and item.get("status") == "in_progress":
        stream.call(call_id, TOOL_NAME, item.get("arguments"), (index, 0))
    if kind == "item.completed":
        result = item.get("result")
        content = result.get("content") if isinstance(result, dict) else None
        text = _mcp_text(content[0]) if isinstance(content, list) and len(content) == 1 else None
        stream.result(call_id, text, (index, 0), name=TOOL_NAME,
                      success=item.get("status") == "completed" and text is not None and not item.get("error"))


def _records(path):
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            record = json.loads(line)
            if isinstance(record, dict):
                yield record


def preserve_history(home, artifacts, transcript):
    try:
        threads = [event.get("thread_id") for event in _records(transcript)
                   if event.get("type") == "thread.started"]
    except (OSError, ValueError):
        return
    if len(threads) != 1 or not isinstance(threads[0], str):
        return
    try:
        thread = str(UUID(threads[0]))
    except ValueError:
        return
    look_in = home / ".codex" / "sessions"
    candidates = list(look_in.rglob(f"rollout-*-{thread}.jsonl"))
    if len(candidates) == 1:
        shutil.copyfile(candidates[0], artifacts / ROLLOUT)


def _context_call(payload, unit):
    if payload.get("type") != "function_call":
        return False
    namespace = payload.get("namespace")
    name = payload.get("name")
    if namespace is None:
        correct_tool = name == f"mcp__{SERVER}__{TOOL_NAME}"
    else:
        correct_tool = name == TOOL_NAME and namespace in (f"mcp__{SERVER}", f"mcp__{SERVER}__")
    if not correct_tool or not isinstance(payload.get("arguments"), str):
        return False
    try:
        return json.loads(payload["arguments"]) == {"unit": unit}
    except json.JSONDecodeError:
        return False


def _context_output(output, expected):
    # The typed rollout item stores the already budgeted model-facing payload, not the MCP result.
    if isinstance(output, str):
        return HEADER.sub("", output, count=1) == expected
    if isinstance(output, list):
        for item in output:
            if not isinstance(item, dict) or item.get("type") != "input_text":
                continue
            text = item.get("text")
            if text == expected:
                return True
            if isinstance(text, str):
                try:
                    parsed = json.loads(text)
                except json.JSONDecodeError:
                    continue
                content = parsed.get("content") if isinstance(parsed, dict) else None
                if isinstance(content, list) and len(content) == 1 and _mcp_text(content[0]) == expected:
                    return True
    return False


def _is_mcp_context_event(record, unit):
    if record.get("type") != "event_msg" or not isinstance(record.get("payload"), dict):
        return False
    payload = record["payload"]
    if payload.get("type") != "item_completed" or not isinstance(payload.get("item"), dict):
        return False
    item = payload["item"]
    return (item.get("type") == "McpToolCall" and item.get("server") == SERVER
            and item.get("tool") == TOOL_NAME and item.get("arguments") == {"unit": unit}
            and item.get("status") == "completed")


def model_context_receipt(artifacts, unit, expected_text):
    path = artifacts / ROLLOUT
    if not path.is_file():
        return False
    try:
        call_id = None
        active_exec_id = None
        exec_called_context = False
        for record in _records(path):
            if active_exec_id is not None and _is_mcp_context_event(record, unit):
                exec_called_context = True
                continue
            if record.get("type") != "response_item" or not isinstance(record.get("payload"), dict):
                continue
            item = record["payload"]
            if call_id is None and _context_call(item, unit):
                call_id = item.get("call_id")
                if not isinstance(call_id, str) or not call_id:
                    return False
            elif (call_id is not None and item.get("type") == "function_call_output"
                  and item.get("call_id") == call_id):
                return _context_output(item.get("output"), expected_text)
            elif item.get("type") == "custom_tool_call" and item.get("name") == "exec":
                cid = item.get("call_id")
                active_exec_id = cid if isinstance(cid, str) and cid else None
                exec_called_context = False
            elif item.get("type") == "custom_tool_call_output" and item.get("call_id") == active_exec_id:
                matched = exec_called_context and _context_output(item.get("output"), expected_text)
                active_exec_id = None
                exec_called_context = False
                if matched:
                    return True
    except (UnicodeError, json.JSONDecodeError):
        return False
    return False


if __name__ == "__main__":
    launcher("codex", configure)
