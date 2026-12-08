import json
from pathlib import Path
import tempfile
import unittest

from codex import ROLLOUT, model_context_receipt


class ReceiptTests(unittest.TestCase):
    def test_requires_matching_tool_result_in_model_history(self):
        envelope = '{"format":"ata.agent-context/0"}'
        call = {"type": "function_call", "name": "ata_context", "namespace": "mcp__fixture",
                "call_id": "real-call", "arguments": '{"unit":"inc"}'}
        full = {"type": "function_call_output", "call_id": "real-call", "output": [
            {"type": "input_text", "text": "Wall time: 0.0200 seconds\nOutput:"},
            {"type": "input_text", "text": envelope},
        ]}
        unrelated = {**full, "call_id": "other-call"}
        truncated = {**full, "output": "Wall time: 0.0200 seconds\nOutput:\n" + envelope[:-2]}
        echo = {"type": "message", "role": "assistant", "content": [{"text": envelope}]}
        wrong_tool = {**call, "namespace": "mcp__other"}
        with tempfile.TemporaryDirectory() as directory:
            artifacts = Path(directory)
            for name, history, expected in [
                ("exact", [call, unrelated, full], True),
                ("model echo", [call, echo], False),
                ("unrelated call", [call, unrelated], False),
                ("truncated", [call, truncated], False),
                ("wrong MCP server", [wrong_tool, full], False),
            ]:
                with self.subTest(name=name):
                    (artifacts / ROLLOUT).write_text(''.join(
                        json.dumps({"type": "response_item", "payload": item}) + '\n'
                        for item in history
                    ), encoding="utf-8")
                    self.assertEqual(model_context_receipt(artifacts, 'inc', envelope), expected)

    def test_accepts_code_mode_exec_only_with_corroborated_mcp_event(self):
        envelope = '{"format":"ata.agent-context/0"}'
        exec_call = {"type": "response_item", "payload": {
            "type": "custom_tool_call", "name": "exec", "call_id": "exec-1", "input": "tools.mcp__fixture__ata_context({unit:'inc'})"}}
        mcp_ok = {"type": "event_msg", "payload": {
            "type": "item_completed", "item": {
                "type": "McpToolCall", "server": "fixture", "tool": "ata_context",
                "arguments": {"unit": "inc"}, "status": "completed"}}}
        mcp_other = {"type": "event_msg", "payload": {
            "type": "item_completed", "item": {
                "type": "McpToolCall", "server": "other", "tool": "ata_context",
                "arguments": {"unit": "inc"}, "status": "completed"}}}
        wrapped = json.dumps({"content": [{"type": "text", "text": envelope}]})
        exec_out = {"type": "response_item", "payload": {
            "type": "custom_tool_call_output", "call_id": "exec-1", "output": [
                {"type": "input_text", "text": "Script completed\nWall time 0.1 seconds\nOutput:\n"},
                {"type": "input_text", "text": wrapped},
            ]}}
        trunc_out = {"type": "response_item", "payload": {
            "type": "custom_tool_call_output", "call_id": "exec-1", "output": [
                {"type": "input_text", "text": json.dumps({"content": [{"type": "text", "text": envelope[:-1]}]})},
            ]}}
        with tempfile.TemporaryDirectory() as directory:
            artifacts = Path(directory)
            for name, records, expected in [
                ("corroborated exec", [exec_call, mcp_ok, exec_out], True),
                ("without mcp event", [exec_call, exec_out], False),
                ("wrong mcp server", [exec_call, mcp_other, exec_out], False),
                ("truncated output", [exec_call, mcp_ok, trunc_out], False),
            ]:
                with self.subTest(name=name):
                    (artifacts / ROLLOUT).write_text(''.join(json.dumps(r) + '\n' for r in records), encoding="utf-8")
                    self.assertEqual(model_context_receipt(artifacts, 'inc', envelope), expected)
