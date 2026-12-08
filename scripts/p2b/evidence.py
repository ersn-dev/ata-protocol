"""H10 receipt = first server delivery + independently framed client tool result."""
import argparse
from dataclasses import dataclass, field
import hashlib
from importlib import import_module
import json
from pathlib import Path
import re


MARKER = 'ata-p2b-context-fixture'
# A neutral mount name avoids omp stripping `ata_` from the original tool name.
SERVER = 'fixture'
NAMES = dict(claude='mcp__fixture__ata_context', gemini='mcp_fixture_ata_context',
             omp='mcp__fixture_ata_context', agy='mcp_fixture_ata_context', codex='ata_context')
EDIT = re.compile(r'(?:^|_)(?:edit|write|replace|apply_patch|bash|run_command|run_shell_command|shell|scaffold|init)(?:_|$)', re.I)


def sha(text):
    return 'sha256:' + hashlib.sha256(text.encode('utf-8')).hexdigest()


def _object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate JSON member')
        result[key] = value
    return result


def obj(value):
    return value if isinstance(value, dict) else {}


def items(value):
    return value if isinstance(value, list) else []


def jsonl(path):
    with path.open(encoding='utf-8', newline='') as stream:
        for line in stream:
            value = json.loads(line, object_pairs_hook=_object)
            if not isinstance(value, dict):
                raise ValueError(f'invalid client/server JSONL object in {path.name}')
            yield value


def single_text(content):
    # The ATA tool publishes exactly one text block. Never extract text from
    # structuredContent or details/rawContent in lieu of model-facing content.
    if isinstance(content, str):
        return content  # Claude's tool_result also accepts a plain string.
    if len(items(content)) == 1:
        block = obj(content[0])
        if block.get('type') == 'text' and isinstance(block.get('text'), str):
            return block['text']
    return None


@dataclass
class Stream:
    provider: str
    unit: str
    calls: dict = field(default_factory=dict)
    requested: bool = False
    first_edit: tuple | None = None
    first_call: str | None = None
    first_result: tuple | None = None
    conversation: str | None = None
    completed_steps: set = field(default_factory=set)

    def call(self, ident, name, args, position):
        if not isinstance(ident, str) or not ident or not isinstance(name, str):
            return
        if name == NAMES[self.provider]:
            self.requested = True
            if self.first_call is None and args == {'unit': self.unit}:
                self.first_call = ident
        if EDIT.search(name) and self.first_edit is None:
            self.first_edit = position
        if ident in self.calls:
            raise ValueError('duplicate client tool call id')
        self.calls[ident] = (name, args)

    def result(self, ident, text, position, *, success, name=None):
        if not isinstance(ident, str):
            return
        call = self.calls.pop(ident, None)
        if not call or call[0] != NAMES[self.provider] or (name is not None and name != call[0]):
            return
        # No client ID in the server delivery log: later result text cannot
        # prove receipt of the first delivery if an earlier call went missing.
        if self.first_result is None and self.first_call == ident and call[1] == {'unit': self.unit}:
            self.first_result = (ident, position, text if success else None)


def agy_event(stream, event, index):
    # Antigravity CLI step_update is host-framed. Only an authoritative tool
    # DONE step in the initialized conversation can carry the tool reply.
    if event.get('event') == 'init':
        ident = event.get('conversation_id')
        if stream.conversation is not None or not isinstance(ident, str) or not ident:
            raise ValueError('ambiguous Antigravity conversation')
        stream.conversation = ident
        return
    if event.get('event') != 'step_update' or stream.conversation is None:
        return
    step = obj(event.get('step_update'))
    if step.get('conversation_id') != stream.conversation or step.get('step_type') != 'tool':
        return
    step_index, name = step.get('step_index'), step.get('tool_name')
    if type(step_index) is not int or step_index < 0 or not isinstance(name, str):
        return
    ident = str(step_index)
    state = step.get('state')
    info = obj(step.get('tool_info'))
    if state not in ('ACTIVE', 'DONE') or ident in stream.completed_steps:
        return
    if ident not in stream.calls:
        stream.call(ident, name, info.get('parameters') if info.get('name') == name else None, (index, 0))
    recorded_name, _ = stream.calls[ident]
    if recorded_name != name:
        raise ValueError('Antigravity tool step changed identity')
    if state == 'DONE':
        stream.completed_steps.add(ident)
        if info.get('name') == name:
            stream.calls[ident] = (name, info.get('parameters'))
            if stream.first_call is None and name == NAMES['agy'] and info.get('parameters') == {'unit': stream.unit}:
                stream.first_call = ident
            stream.result(ident, info.get('output'), (index, 0), success=not info.get('error'))


def parse_stream(provider, unit, events):
    stream = Stream(provider, unit)
    for index, event in enumerate(events):
        kind = event.get('type')
        message = obj(event.get('message'))
        role = message.get('role')
        if provider == 'claude' and event.get('parent_tool_use_id') is None:
            for offset, raw in enumerate(items(message.get('content'))):
                block = obj(raw)
                if kind == role == 'assistant' and block.get('type') == 'tool_use':
                    stream.call(block.get('id'), block.get('name'), block.get('input'), (index, offset))
                elif kind == role == 'user' and block.get('type') == 'tool_result':
                    stream.result(block.get('tool_use_id'), single_text(block.get('content')),
                                  (index, offset), success=not block.get('is_error', False))
        elif provider == 'gemini':
            if kind == 'tool_use':
                stream.call(event.get('tool_id'), event.get('tool_name'), event.get('parameters'), (index, 0))
            elif kind == 'tool_result':
                stream.result(event.get('tool_id'), event.get('output'), (index, 0),
                              success=event.get('status') == 'success' and not event.get('error'))
        elif provider == 'omp' and kind == 'message_end':
            if role == 'assistant':
                for offset, raw in enumerate(items(message.get('content'))):
                    block = obj(raw)
                    if block.get('type') == 'toolCall':
                        # omp adds an optional internal intent field to the wire tool schema.
                        args = {k: v for k, v in obj(block.get('arguments')).items() if k != 'i'}
                        stream.call(block.get('id'), block.get('name'), args, (index, offset))
            elif role == 'toolResult':
                stream.result(message.get('toolCallId'), single_text(items(message.get('content'))),
                              (index, 0), name=message.get('toolName', ''), success=message.get('isError') is False)
        elif provider == 'agy':
            agy_event(stream, event, index)
        elif provider == 'codex':
            import_module('codex').parse_event(stream, event, index)
    return stream


def gemini_history_text(history, ident, unit):
    # v0.72.1 CLI stores the scheduler's actual responseParts on the Gemini
    # message's toolCalls. Stream tool_result.output is UI-only, not evidence
    # alone. Unwrap only the tagged MCP-to-model wrapper, with no normalization.
    messages = {}
    for record in history:
        if '$rewindTo' in record or '$patch' in record or 'messages' in obj(record.get('$set')):
            # This probe never rewinds or compacts its first context turn.
            return None
        if record.get('type') == 'gemini' and isinstance(record.get('id'), str):
            # The journal appends full message replacements with the same ID.
            messages[record['id']] = record
    calls = [obj(raw) for message in messages.values() for raw in items(message.get('toolCalls'))
             if obj(raw).get('id') == ident]
    if len(calls) != 1:
        return None
    call = calls[0]
    if call.get('name') != NAMES['gemini'] or call.get('args') != {'unit': unit} or call.get('status') != 'success':
        return None
    result = items(call.get('result'))
    if len(result) != 1:
        return None
    reply = obj(obj(result[0]).get('functionResponse'))
    if reply.get('id') != ident or reply.get('name') != NAMES['gemini']:
        return None
    output = obj(reply.get('response')).get('output')
    prefix, suffix = '<untrusted_context>\n', '\n</untrusted_context>'
    if isinstance(output, str) and output.startswith(prefix) and output.endswith(suffix):
        return output[len(prefix):-len(suffix)]
    return None


def verify(provider, unit, transcript, delivery_log, *, gemini_history=None, workspace_changed=False, finished=True):
    result = {'classification': 'transport-failed'}
    first = None
    try:
        if delivery_log.is_file():
            first = next(jsonl(delivery_log), None)
        stream = parse_stream(provider, unit, jsonl(transcript))
        result['context_requested'] = stream.requested
        result['context_before_edit'] = None
        if workspace_changed and stream.first_result is not None and stream.first_edit is not None:
            result['context_before_edit'] = stream.first_result[1] < stream.first_edit
        if first is None:
            if finished and not stream.requested:
                result['classification'] = 'not-requested'
            else:
                result['reason'] = 'no server delivery'
            return result, None
        recorded = first.get('envelope_digest')
        client = obj(first.get('clientInfo'))
        if (first.get('unit') != unit or not isinstance(recorded, str) or
                not re.fullmatch(r'sha256:[0-9a-f]{64}', recorded) or
                first.get('protocol_version') not in ('2025-06-18', '2025-11-25') or
                not isinstance(client.get('name'), str) or not client['name'] or
                not isinstance(client.get('version'), str) or not client['version']):
            result['reason'] = 'invalid first server delivery record'
            return result, None
        result['delivery'] = dict(unit=unit, envelope_digest=recorded, protocol_version=first['protocol_version'],
                                  clientInfo={k: client[k] for k in ('name', 'version')})
        if stream.first_result is None:
            result['reason'] = 'no correlated successful context result in client transcript'
            return result, None
        ident, _, text = stream.first_result
        if provider == 'gemini' and (gemini_history is None or text != gemini_history_text(jsonl(gemini_history), ident, unit)):
            result['reason'] = 'Gemini display result does not match its saved model-facing functionResponse'
            return result, None
        if not isinstance(text, str) or sha(text) != recorded:
            result['reason'] = 'first client context text does not match delivery digest'
            return result, None
        if provider == 'codex' and not import_module('codex').model_context_receipt(transcript.parent, unit, text):
            result['reason'] = 'Codex rollout lacks a matching model-facing function_call_output'
            return result, None
        envelope = obj(json.loads(text, object_pairs_hook=_object))
        if envelope.get('format') != 'ata.agent-context/0' or envelope.get('unit') != unit or not any(
            isinstance(obj(block).get('source'), str) and block['source'].startswith('tool:') and
            isinstance(block.get('body'), str) and MARKER in block['body'] for block in items(envelope.get('text'))
        ):
            result['reason'] = 'invalid envelope or missing fixture contribution'
            return result, None
        result.update(classification='received', envelope_digest=recorded)
        return result, text
    except (OSError, ValueError, UnicodeError) as exc:
        # Never put provider content, credentials, or malformed JSON in reports.
        result['reason'] = f'unreadable or ambiguous evidence ({type(exc).__name__})'
        return result, None


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('client', choices=NAMES)
    parser.add_argument('unit')
    parser.add_argument('transcript', type=Path)
    parser.add_argument('delivery_log', type=Path)
    parser.add_argument('--gemini-history', type=Path)
    args = parser.parse_args()
    report, _ = verify(args.client, args.unit, args.transcript, args.delivery_log, gemini_history=args.gemini_history)
    print(json.dumps(report))
    raise SystemExit(report['classification'] != 'received')
