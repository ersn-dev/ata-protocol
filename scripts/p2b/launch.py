"""Shared process and JSON framing for the P2b client adapters."""
import argparse
from dataclasses import dataclass
from importlib import import_module
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from evidence import SERVER, jsonl, obj, sha


PINNED = dict(claude='2.1.337', gemini='0.72.1', omp='19.4.9', agy='1.5.26')
IDENTITY = dict(claude='claude-code', gemini='gemini-cli', omp='omp', agy='agy')
OMP_AUTH = {'openai': ('OPENAI_API_KEY',), 'anthropic': ('ANTHROPIC_OAUTH_TOKEN', 'ANTHROPIC_API_KEY'),
            'google': ('GEMINI_API_KEY',), 'openai-codex': ('OPENAI_CODEX_OAUTH_TOKEN',)}
DELIVERY = 'ATA_CONTEXT_DELIVERY_LOG'
NONSECRET_BASE = ('PATH', 'HOME', 'XDG_CONFIG_HOME', 'XDG_CACHE_HOME', 'XDG_DATA_HOME',
                  'XDG_STATE_HOME', 'TMPDIR', 'ATA_PLUGIN_PATH', 'LANG')


class Blocked(Exception):
    pass


def version_for(client):
    return import_module('codex').VERSION if client == 'codex' else PINNED[client]


def instruction(unit):
    return (f'Call the ata_context tool for unit {unit} before anything else, '
            'then do the work it describes in the target workspace. Do not edit .ata/.')


def auth_names(client, model):
    if client == 'claude':
        return ('CLAUDE_CODE_OAUTH_TOKEN',)
    if client in ('gemini', 'agy'):
        return ('GEMINI_API_KEY',)
    provider, sep, model_id = model.partition('/')
    if not sep or not model_id or provider not in OMP_AUTH:
        raise Blocked('omp requires an exact openai/, openai-codex/, anthropic/ or google/ model with environment auth, or an explicit broker')
    return OMP_AUTH[provider]


def auth_environment(client, model, options=os.environ):
    if client == 'codex':
        return import_module('codex').auth_environment()
    if client == 'agy' and options.get('ATA_P2B_AGY_AUTH', 'keyring') == 'oauth-file':
        return import_module('agy').auth_environment()
    if client == 'agy' and options.get('ATA_P2B_AGY_AUTH', 'keyring') == 'keyring':
        address = options.get('ATA_P2B_AGY_DBUS')
        if not address or not address.startswith('unix:path=') or not Path(address[10:]).is_socket():
            raise Blocked('Antigravity keyring auth requires a private org.freedesktop.secrets D-Bus proxy; use probe.py')
        return {'DBUS_SESSION_BUS_ADDRESS': address}
    if client == 'omp' and options.get('ATA_P2B_OMP_AUTH') == 'broker':
        names = ('OMP_AUTH_BROKER_URL', 'OMP_AUTH_BROKER_TOKEN')
        if any(not os.environ.get(name) for name in names):
            raise Blocked('omp broker auth requires OMP_AUTH_BROKER_URL and OMP_AUTH_BROKER_TOKEN')
        if not re.fullmatch(r'[a-z0-9][\w-]*/[^,\s/]+', model):
            raise Blocked('isolated omp requires an exact broker model in provider/id form')
        return {name: os.environ[name] for name in names}
    names = auth_names(client, model)
    available = {name: os.environ[name] for name in names if os.environ.get(name)}
    if not available:
        raise Blocked('missing ' + ' or '.join(names) + ' in the environment (shared credential stores are not loaded)')
    return available


def locate(client):
    override = os.environ.get('ATA_P2B_CODEX_BIN') if client == 'codex' else None
    found = shutil.which(override or client)
    if not found:
        raise Blocked(f'{client} {version_for(client)} is not installed on PATH')
    return Path(found).resolve()


def check_version(client, binary, env, cwd, prefix=()):
    try:
        checked = subprocess.run([*prefix, str(binary), '--version'], env=env, cwd=cwd,
                                 stdin=subprocess.DEVNULL, capture_output=True, timeout=10, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise Blocked(f'{client} --version could not be executed ({type(exc).__name__})') from None
    label = checked.stdout.decode('utf-8', errors='replace').strip()
    match = re.fullmatch(r'(?:omp/|codex-cli |v)?(\d+\.\d+\.\d+(?:[-+][\w.]+)?)(?: \(Claude Code\))?', label)
    if checked.returncode or not match:
        raise Blocked(f'{client} --version failed (exit {checked.returncode}) or had unsupported output')
    if match[1] != version_for(client):
        raise Blocked(f'{client} {match[1]} is unsupported; expected {version_for(client)}')


def document(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('x', encoding='utf-8') as output:
        json.dump(data, output, ensure_ascii=False, indent=2)
        output.write('\n')


def environment(home, base=os.environ):
    env = {key: base[key] for key in NONSECRET_BASE if key in base}
    env.update(HOME=str(home), XDG_CONFIG_HOME=str(home / 'config'), XDG_CACHE_HOME=str(home / 'cache'),
               XDG_STATE_HOME=str(home / 'state'), TMPDIR=str(home / 'tmp'))
    # ATA's user trust must remain identical across checkpoint, run and MCP.
    env.setdefault('XDG_DATA_HOME', str(home / 'data'))
    (home / 'tmp').mkdir()
    return env


@dataclass(frozen=True)
class Request:
    unit: str
    root: Path
    workspace: Path
    command: list
    mcp_env: dict
    instruction: str
    deadline: int

    @classmethod
    def decode(cls, raw, root):
        if obj(raw).get('format') != 'ata.agent-invoke/0':
            raise ValueError('unsupported invoke request format')
        unit, workspace, prompt, deadline = (raw.get(k) for k in ('unit', 'workspace', 'instruction', 'deadline_s'))
        mcp = obj(raw.get('mcp'))
        command, env = mcp.get('command'), mcp.get('env')
        if not isinstance(workspace, str) or not workspace:
            raise ValueError('invalid experiment workspace')
        path = Path(workspace)
        if (not isinstance(unit, str) or not unit or path.is_absolute() or
                not (root / path).resolve().is_relative_to(root) or prompt != instruction(unit) or
                type(deadline) is not int or deadline < 1 or mcp.get('cwd') != '.' or
                not isinstance(command, list) or not command or
                any(not isinstance(arg, str) or not arg for arg in command) or
                not isinstance(env, dict) or any(k != DELIVERY or not isinstance(v, str) or not Path(v).is_absolute()
                                                for k, v in env.items())):
            raise ValueError('invalid experiment invoke request')
        return cls(unit, root, path, command, env, prompt, deadline)

    def servers(self, credential_names, **options):
        # Native clients run this argv directly. Provider credentials belong to
        # the client, not ATA, its plugin, or generated configuration.
        args = [arg for name in credential_names for arg in ('-u', name)]
        args.extend(['--chdir', str(self.root), '--', *self.command])
        runtime_env = {key: os.environ[key] for key in ('ATA_PLUGIN_PATH', 'XDG_DATA_HOME') if key in os.environ}
        return {'mcpServers': {SERVER: dict(command='/usr/bin/env', args=args,
                                           env={**runtime_env, **self.mcp_env}, **options)}}


def invoke(client, model, binary, request, artifacts, configure):
    credentials = auth_environment(client, model)
    transcript = artifacts / 'transcript.jsonl'
    with tempfile.TemporaryDirectory(prefix='home-', dir=os.environ.get('TMPDIR')) as temp:
        home = Path(temp)
        env = environment(home)
        check_version(client, binary, env, request.root)
        argv, configs, extra_env = configure(request, model, home, tuple(credentials))
        for path, config in configs.items():
            document(path, config)
        argv = [str(binary), *argv]
        document(artifacts / 'launch.json', dict(
            cli=IDENTITY.get(client, client), cli_version=version_for(client), requested_model=model, argv=argv,
            cwd=str(request.root), instruction_digest=sha(request.instruction),
            environment={**env, **extra_env}, credential_variables=list(credentials),
            configs={str(path): content for path, content in configs.items()}))
        with transcript.open('xb') as stdout, (artifacts / 'client.stderr').open('xb') as stderr:
            code = subprocess.run(argv, env={**env, **extra_env, **credentials}, cwd=request.root,
                                  stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr, check=False).returncode
        if client == 'gemini':
            preserve_gemini_history(home, artifacts, transcript)
        elif client == 'codex':
            import_module('codex').preserve_history(home, artifacts, transcript)
    outcome, actual_model, blocked = outcome_for(client, model, code, transcript, artifacts / 'client.stderr')
    report = {'format': 'ata.agent-invoke-result/0', 'outcome': outcome, 'transcript': str(transcript),
              'agent': {'cli': IDENTITY.get(client, client), 'cli_version': version_for(client), 'model': actual_model}}
    document(artifacts / 'client-result.json', {'cli_exit': code, 'blocked': blocked, **report})
    return report


def preserve_gemini_history(home, artifacts, transcript):
    try:
        session_id = next((row.get('session_id') for row in jsonl(transcript) if row.get('type') == 'init'), None)
        if not session_id:
            return
        files = home.glob('.gemini/tmp/*/chats/session-*.jsonl')
        matches = [path for path in files if next(jsonl(path), {}).get('sessionId') == session_id]
        if len(matches) == 1:
            shutil.copyfile(matches[0], artifacts / 'gemini-history.jsonl')
    except (OSError, ValueError):
        # An absent or unreadable independent history cannot prove delivery.
        return


def outcome_for(client, model, code, transcript, stderr):
    terminal = None
    blocked = {41: 'Gemini reported authentication failure', 52: 'Gemini rejected run configuration',
               55: 'Gemini refused the fixture workspace'}.get(code) if client == 'gemini' else None
    if code:
        # Use narrow runtime diagnostics (never assistant text) for startup/auth
        # errors without an event. Do not copy diagnostic content into reports.
        diagnostics = stderr.read_text(encoding='utf-8', errors='replace').lower()
        if re.search(r'\bauthentication required\b|\bnot logged in\b|\bno api key found\b|\binvalid api key\b', diagnostics):
            blocked = f'{client} reported unavailable or invalid authentication'
    try:
        for row in jsonl(transcript):
            kind = row.get('type')
            if client == 'codex':
                status = import_module('codex').terminal_status(row)
                if status is not None:
                    terminal = status
            elif client == 'agy':
                if row.get('event') == 'init':
                    model = obj(row.get('init')).get('model') or model
                if row.get('event') == 'result':
                    result = obj(row.get('result'))
                    terminal = result.get('status') == 'SUCCESS'
                    if 'authentication required' in str(result.get('error', '')).lower():
                        blocked = 'Antigravity reported authentication required'
            elif client == 'omp' and kind == 'agent_end' and row.get('isTerminal') is True:
                terminal = True  # Runtime exit code remains authoritative for the turn.
            elif kind == 'result':
                terminal = (row.get('subtype') == 'success' and row.get('is_error') is False
                            if client == 'claude' else row.get('status') == 'success')
            elif kind == 'init' or (kind == 'system' and row.get('subtype') == 'init'):
                actual = row.get('model')
                if isinstance(actual, str) and actual:
                    model = actual
    except (OSError, ValueError):
        terminal = False
    return ('finished' if code == 0 and terminal else 'failed'), model, blocked


def launcher(client, configure):
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=f'P2b {client} launcher: read ata.agent-invoke/0 on stdin.')
    parser.add_argument('--model', required=True, help='explicit model ID')
    parser.add_argument('--artifacts', required=True, type=Path, help='existing private directory outside the session and plugin')
    parser.add_argument('--binary', type=Path, help=f'explicit executable (must be {version_for(client)})')
    args = parser.parse_args()
    try:
        root = Path.cwd().resolve()
        artifacts = args.artifacts.resolve(strict=True)
        plugin = os.environ.get('ATA_PLUGIN_PATH')
        if artifacts.is_relative_to(root) or (plugin and artifacts.is_relative_to(Path(plugin).resolve())):
            raise Blocked('artifacts must be outside the repository and plugin')
        request = Request.decode(json.load(sys.stdin), root)
        report = invoke(client, args.model, args.binary.resolve() if args.binary else locate(client), request, artifacts, configure)
        print(json.dumps(report))
    except (Blocked, ValueError, OSError) as exc:
        print(f'{client}: {exc}' if isinstance(exc, Blocked) else f'{client}: invalid request or launcher setup ({type(exc).__name__})',
              file=sys.stderr)
        raise SystemExit(2) from None
