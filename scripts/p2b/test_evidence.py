"""Offline evidence-shape tests; no agent executables, auth or network."""
import json
from pathlib import Path
import tempfile
import unittest

from evidence import MARKER, NAMES, sha, verify


UNIT = 'inc'
PARAMS = {'unit': UNIT}
TEXT = json.dumps({'format': 'ata.agent-context/0', 'unit': UNIT,
                   'text': [{'source': 'tool:inc-fixture', 'body': f'{MARKER} λ'}]},
                  ensure_ascii=False, separators=(',', ':'), sort_keys=True)


def text_block(text=TEXT):
    return {'type': 'text', 'text': text}


def message(kind, *blocks):
    return {'type': kind, 'message': {'role': kind, 'content': blocks}}


def agy_step(kind, *, ident=3, conversation='c', **content):
    return {'event': 'step_update', 'step_update': {'conversation_id': conversation,
            'step_index': ident, 'step_type': kind, 'state': 'DONE', **content}}


def paired(provider, *, ident='31', text=TEXT):
    name = NAMES[provider]
    if provider == 'claude':
        return [message('assistant', {'type': 'tool_use', 'id': ident, 'name': name, 'input': PARAMS}),
                message('user', {'type': 'tool_result', 'tool_use_id': ident, 'content': [text_block(text)]})]
    if provider == 'gemini':
        return [{'type': 'tool_use', 'tool_id': ident, 'tool_name': name, 'parameters': PARAMS},
                {'type': 'tool_result', 'tool_id': ident, 'status': 'success', 'output': text}]
    if provider == 'agy':
        return [{'event': 'init', 'conversation_id': 'c', 'init': {'tools': [name]}},
                agy_step('tool', ident=int(ident), tool_name=name,
                         tool_info={'name': name, 'parameters': PARAMS, 'output': text})]
    return [{'type': 'message_end', 'message': {'role': 'assistant', 'content': [
                {'type': 'toolCall', 'name': name, 'id': ident, 'arguments': dict(PARAMS, i='Getting context')}]}},
            {'type': 'message_end', 'message': {'role': 'toolResult', 'toolCallId': ident, 'toolName': name,
                                               'isError': False, 'content': [text_block(text)]}}]


def gemini_history(text=TEXT):
    name = NAMES['gemini']
    call = {'name': name, 'args': PARAMS, 'id': '31', 'status': 'success',
            'result': [{'functionResponse': {'id': '31', 'name': name, 'response': {
                'output': f'<untrusted_context>\n{text}\n</untrusted_context>'}}}]}
    base = {'type': 'gemini', 'id': 'message-1', 'content': []}
    return [base, dict(base, toolCalls=[call]), dict(base, toolCalls=[call], model='gemini-fixture')]


class Receipts(unittest.TestCase):
    def evidence(self, provider, rows, *, delivered=TEXT, history=None, workspace_changed=False):
        with tempfile.TemporaryDirectory() as scratch:
            paths = [Path(scratch) / name for name in ('client', 'delivery', 'history')]
            delivery = [] if delivered is None else [dict(unit=UNIT, envelope_digest=sha(delivered),
                protocol_version='2025-11-25', clientInfo={'name': provider, 'version': '0.0.0'})]
            for path, data in zip(paths, (rows, delivery, history)):
                if data is not None:
                    path.write_text(''.join(json.dumps(row) + '\n' for row in data), encoding='utf-8')
            return verify(provider, UNIT, paths[0], paths[1], gemini_history=paths[2] if history else None,
                          workspace_changed=workspace_changed)

    def test_real_tool_result_preserves_utf8_bytes(self):
        for provider in ('claude', 'gemini', 'omp', 'agy'):
            with self.subTest(provider=provider):
                report, text = self.evidence(provider, paired(provider), history=gemini_history())
                self.assertEqual((report['classification'], text), ('received', TEXT))

    def test_assistant_echo_of_structured_event_is_not_evidence(self):
        for provider in ('claude', 'gemini', 'omp', 'agy'):
            use, result = paired(provider)
            literal = json.dumps(result)
            echoes = {
                'claude': message('assistant', text_block(literal)),
                'gemini': {'type': 'message', 'role': 'assistant', 'content': literal},
                'omp': {'type': 'message_end', 'message': {'role': 'assistant', 'content': [text_block(literal)]}},
                'agy': agy_step('agent_response', text_delta=literal, tool_info=result['step_update']['tool_info'])
                if provider == 'agy' else None,
            }
            with self.subTest(provider=provider):
                report, _ = self.evidence(provider, [use, echoes[provider]], history=gemini_history())
                self.assertEqual(report['classification'], 'transport-failed')

    def test_result_from_different_call_or_conversation_is_not_evidence(self):
        for provider in ('claude', 'gemini', 'omp', 'agy'):
            use, _ = paired(provider)
            _, other_result = paired(provider, ident='92')
            if provider == 'agy':
                other_result['step_update']['conversation_id'] = 'unrelated'
            with self.subTest(provider=provider):
                report, _ = self.evidence(provider, [use, other_result], history=gemini_history())
                self.assertEqual(report['classification'], 'transport-failed')

    def test_later_identical_result_cannot_repair_corrupt_first_result(self):
        report, _ = self.evidence('claude', paired('claude', text=TEXT + ' ') + paired('claude', ident='32'))
        self.assertEqual(report['classification'], 'transport-failed')

    def test_later_success_cannot_mask_a_missing_first_result(self):
        call, _ = paired('omp')
        report, _ = self.evidence('omp', [call, *paired('omp', ident='32')])
        self.assertEqual(report['classification'], 'transport-failed')

    def test_gemini_display_does_not_prove_model_facing_content(self):
        report, _ = self.evidence('gemini', paired('gemini'), history=gemini_history('[truncated]'))
        self.assertEqual(report['classification'], 'transport-failed')

    def test_omp_raw_mcp_metadata_does_not_prove_model_facing_content(self):
        use, result = paired('omp', text='[truncated]')
        result['message']['details'] = {'rawContent': [text_block()]}
        report, _ = self.evidence('omp', [use, result])
        self.assertEqual(report['classification'], 'transport-failed')

    def test_marker_in_ata_text_does_not_prove_fixture(self):
        text = TEXT.replace('tool:inc-fixture', 'ata')
        report, _ = self.evidence('claude', paired('claude', text=text), delivered=text)
        self.assertEqual(report['classification'], 'transport-failed')

    def test_no_call_differs_from_failed_transport(self):
        report, _ = self.evidence('claude', [message('assistant', text_block())], delivered=None)
        self.assertEqual(report['classification'], 'not-requested')
        report, _ = self.evidence('claude', paired('claude')[:1], delivered=None)
        self.assertEqual(report['classification'], 'transport-failed')

    def test_edit_requested_before_context_result(self):
        edit = message('assistant', {'type': 'tool_use', 'id': 'edit', 'name': 'Edit', 'input': {}})
        use, result = paired('claude')
        report, _ = self.evidence('claude', [use, edit, result], workspace_changed=True)
        self.assertIs(report['context_before_edit'], False)
        report, _ = self.evidence('claude', [use, result, edit], workspace_changed=True)
        self.assertIs(report['context_before_edit'], True)


if __name__ == '__main__':
    unittest.main()
