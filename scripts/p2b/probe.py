"""Run H10 against repeatable ATA checkpoints (Linux bubblewrap, Python 3.10+)."""
import argparse
from contextlib import contextmanager
import hashlib
from importlib import import_module
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile

from evidence import sha, verify
from launch import (DELIVERY, Blocked, auth_environment, check_version, document, environment,
                    instruction, locate, version_for)


SCRIPTS = Path(__file__).resolve().parent
PATHS = ('claude', 'gemini', 'omp')


def tree(root):
    # Reject symlinks, special files and external hardlinks: a manifest cannot
    # claim the whole fixture is mounted read-only while referring outside it.
    snapshot = {}
    if not root.is_dir() or root.is_symlink():
        raise Blocked('fixture tree is unavailable or not a directory')
    snapshot['.'] = {'kind': 'directory', 'mode': stat.S_IMODE(root.stat().st_mode)}
    for directory, dirs, files in os.walk(root, followlinks=False):
        for name in [*dirs, *files]:
            path = Path(directory) / name
            metadata = path.lstat()
            mode = metadata.st_mode
            if stat.S_ISDIR(mode):
                entry = {'kind': 'directory'}
            elif stat.S_ISREG(mode) and metadata.st_nlink == 1:
                digest = hashlib.sha256()
                with path.open('rb') as stream:
                    for block in iter(lambda: stream.read(131072), b''):
                        digest.update(block)
                entry = {'kind': 'file', 'sha256': digest.hexdigest()}
            else:
                raise Blocked(f'fixture tree contains a link/special entry: {path.relative_to(root)}')
            snapshot[str(path.relative_to(root))] = {**entry, 'mode': stat.S_IMODE(mode)}
    return snapshot


def sandbox(bwrap, cwd, writable=(), readonly=(), *, network=False):
    args = [bwrap, '--unshare-pid', '--unshare-ipc', '--unshare-uts', '--die-with-parent', '--cap-drop', 'ALL',
            '--dev', '/dev', '--proc', '/proc', '--tmpfs', '/tmp']
    if not network:
        args.append('--unshare-net')
    args.extend(['--ro-bind', '/usr', '/usr'])
    for path in map(Path, ('/bin', '/sbin', '/lib', '/lib64')):
        if path.is_symlink():
            args.extend(['--symlink', os.readlink(path), str(path)])
        elif path.is_dir():
            args.extend(['--ro-bind', str(path), str(path)])
    # Deliberately don't mount host home, project parents, /run, or /etc wholesale.
    system = ('/etc/resolv.conf', '/etc/hosts', '/etc/nsswitch.conf', '/etc/passwd', '/etc/group',
              '/etc/ld.so.cache', '/etc/ssl/certs', '/etc/ssl/cert.pem', '/etc/ca-certificates',
              '/etc/pki', '/etc/localtime')
    for path in map(Path, system):
        if path.exists():
            args.extend(['--ro-bind', str(path.resolve()), str(path)])
    for path in writable:
        args.extend(['--bind', str(path), str(path)])
    for path in dict.fromkeys(readonly):
        args.extend(['--ro-bind', str(path), str(path)])
    return [*args, '--chdir', str(cwd), '--']


def run(argv, env, cwd, artifacts, stem, timeout):
    with (artifacts / f'{stem}.stdout').open('xb') as out, (artifacts / f'{stem}.stderr').open('xb') as err:
        with subprocess.Popen(argv, env=env, cwd=cwd, stdout=out, stderr=err,
                              stdin=subprocess.DEVNULL, start_new_session=True) as child:
            try:
                return child.wait(timeout=timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()
                if isinstance(exc, KeyboardInterrupt):
                    raise
                return None


@contextmanager
def filtered_keyring(scratch, needed):
    if not needed:
        yield {}
        return
    proxy = shutil.which('xdg-dbus-proxy')
    address = os.environ.get('DBUS_SESSION_BUS_ADDRESS', '')
    if not proxy or not address.startswith('unix:'):
        raise Blocked('Antigravity keyring needs xdg-dbus-proxy and a local D-Bus session bus')
    target = scratch / 'secrets-bus'
    reader, writer = socket.socketpair()
    with reader, writer:
        fd = writer.fileno()
        with subprocess.Popen([proxy, f'--fd={fd}', address, str(target), '--filter',
                               '--talk=org.freedesktop.secrets'], pass_fds=(fd,),
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
            writer.close()
            try:
                if not select.select([reader], [], [], 5)[0] or not reader.recv(1) or not target.is_socket():
                    raise Blocked('could not start the filtered org.freedesktop.secrets keyring proxy')
                yield {'ATA_P2B_AGY_DBUS': f'unix:path={target}'}
            finally:
                child.terminate()


def model_for(args, route):
    client = {'claude': args.claude_client, 'gemini': args.gemini_client, 'omp': 'omp'}[route]
    model = getattr(args, f'{route}_model')
    if client == 'agy' and model is None:
        model = import_module('agy').MODEL
    return client, model


def client_setup(client, model, env, root, make_sandbox):
    if not model or model.startswith('-') or any(c in model for c in ('\n', '\r', '\0')):
        raise Blocked(f'{client} requires an explicit model ID')
    binary = locate(client)
    check_version(client, binary, env, root, make_sandbox((binary,), network=False))
    # Presence checks only; the CLI itself handles authentication when launched.
    credentials = auth_environment(client, model, env)
    if client == 'codex':
        auth_paths = tuple(import_module('codex').auth_binds())
    elif client == 'agy' and env.get('ATA_P2B_AGY_AUTH') == 'oauth-file':
        auth_paths = tuple(import_module('agy').auth_binds())
    else:
        auth_paths = ()
    return binary, credentials, auth_paths


def run_path(args, client, model, bwrap, scratch, artifacts, baseline, *, setup_only=False):
    root, home = scratch / 'repo', scratch / 'home'
    root.mkdir()
    home.mkdir()
    env = environment(home, {'PATH': '/usr/local/bin:/usr/bin:/bin', 'LANG': 'C.UTF-8',
                             'ATA_PLUGIN_PATH': str(args.plugin)})
    env.update(ATA_P2B_ROOT=str(root), ATA_P2B_PLUGIN=str(args.plugin), ATA_P2B_ATA=str(args.ata),
               ATA_P2B_UNIT=args.unit, ATA_P2B_WORKSPACE=args.workspace)
    readonly = (args.plugin, args.ata, args.mcp, args.fixture_command, SCRIPTS, *args.runtime_dir)

    def scoped(extra=(), network=False):
        return sandbox(bwrap, root, (scratch, artifacts), (*readonly, *extra), network=network)

    before = tree(args.plugin)
    document(artifacts / 'plugin-before.json', before)
    state = {'client': client, 'requested_model': model}
    text = None
    try:
        if before != baseline:
            raise Blocked('fixture plugin tree differs from the initial snapshot')
        setup = run([*scoped(), str(args.fixture_command)], env, root, artifacts, 'checkpoint', 60)
        if setup != 0:
            raise Blocked(f'fixture checkpoint command returned {setup if setup is not None else "timeout"}; see checkpoint.stderr')
        workspace = (root / args.workspace).resolve()
        if not workspace.is_relative_to(root):
            raise Blocked('fixture target workspace escaped its fresh repository')
        workspace_before = tree(workspace)
        if setup_only:
            state['classification'] = 'setup-only'
            return state, None
        env.update(ATA_P2B_AGY_AUTH=args.agy_auth, ATA_P2B_OMP_AUTH=args.omp_auth)
        with filtered_keyring(scratch, client == 'agy' and args.agy_auth == 'keyring') as keyring:
            env.update(keyring)
            binary, credentials, auth_paths = client_setup(client, model, env, root, scoped)
            logfile = artifacts / 'delivery.jsonl'
            env.update(ATA_MCP=str(args.mcp), **{DELIVERY: str(logfile)})
            if client == 'omp':
                argv = [sys.executable, '-B', str(SCRIPTS / 'direct.py'), '--unit', args.unit,
                        '--workspace', args.workspace, '--deadline-s', str(args.deadline_s), '--mcp', str(args.mcp),
                        '--binary', str(binary), '--model', model, '--artifacts', str(artifacts)]
            else:
                argv = [str(args.ata), '--repo', str(root), '--json', 'run', args.unit, '--attempts', '1',
                        '--deadline-s', str(args.deadline_s), '--', sys.executable, '-B', str(SCRIPTS / f'{client}.py'),
                        '--binary', str(binary), '--model', model, '--artifacts', str(artifacts)]
            sandbox_argv = [*scoped((binary, *auth_paths), network=True), *argv]
            auth_mounts = {str(path) for path in auth_paths}
            document(artifacts / 'probe-argv.json', [
                '<read-only credential mount>' if arg in auth_mounts else arg for arg in sandbox_argv])
            code = run(sandbox_argv, {**env, **credentials}, root, artifacts, 'run', args.deadline_s + 15)
        state['run_exit'] = code
        report_file = artifacts / 'client-result.json'
        report = json.loads(report_file.read_text(encoding='utf-8')) if report_file.is_file() else {}
        changed = workspace_before != tree(workspace)
        state.update(workspace_changed=changed, transport_outcome=report.get('outcome'), agent=report.get('agent'))
        if report.get('blocked') and not logfile.exists():
            raise Blocked(report['blocked'])
        transcript = artifacts / 'transcript.jsonl'
        if not transcript.is_file() and not logfile.exists() and code is not None:
            raise Blocked(f'launcher failed before producing client evidence (exit {code}); see run.stderr')
        receipt, text = verify(client, args.unit, transcript, logfile,
                               gemini_history=artifacts / 'gemini-history.jsonl', workspace_changed=changed,
                               finished=report.get('outcome') == 'finished')
        state.update(receipt)
    except Blocked as exc:
        state.update(classification='blocked', reason=str(exc))
    finally:
        after = tree(args.plugin)
        document(artifacts / 'plugin-after.json', after)
        state['plugin_unchanged'] = before == after == baseline
    return state, text


def absolute(value):
    path = Path(value)
    if not path.is_absolute():
        raise argparse.ArgumentTypeError('expected an absolute path')
    return path.resolve()


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__, epilog=(
        'Fixture: install plugin separately; --fixture-command runs with no argv from a fresh session and receives '
        'ATA_P2B_{ROOT,PLUGIN,ATA,UNIT,WORKSPACE}. It must run init, discover, record and scaffold. '
        'Use external scratch paths. --runtime-dir can bind a trusted CLI installation read-only (not a home).'))
    for option in ('root', 'plugin', 'artifacts', 'fixture-command', 'ata', 'mcp'):
        parser.add_argument(f'--{option}', type=absolute, required=True)
    parser.add_argument('--unit', default='inc')
    parser.add_argument('--workspace', default='port')
    parser.add_argument('--deadline-s', type=int, default=300)
    parser.add_argument('--runtime-dir', type=absolute, action='append', default=[])
    parser.add_argument('--path', choices=PATHS, action='append', help='select a route; defaults to all three')
    parser.add_argument('--claude-client', choices=('claude', 'codex'), default='claude')
    parser.add_argument('--gemini-client', choices=('gemini', 'agy'), default='gemini')
    parser.add_argument('--claude-model', help='explicit Claude or Codex model ID')
    parser.add_argument('--gemini-model', help='explicit Gemini model ID (agy defaults to gemini-4-hydrogen-low)')
    parser.add_argument('--omp-model', help='explicit provider/model ID')
    parser.add_argument('--agy-auth', choices=('keyring', 'oauth-file', 'api-key'), default='keyring')
    parser.add_argument('--omp-auth', choices=('env', 'broker'), default='env', help='existing auth-broker consumes existing credentials; no fallback')
    parser.add_argument('--setup-only', action='store_true', help='provision one offline checkpoint; never launch a client')
    return parser, parser.parse_args()


def main():
    parser, args = parse_args()
    bwrap = shutil.which('bwrap')
    if not bwrap:
        parser.error('bubblewrap is required (no writable-plugin fallback)')
    if not args.root.is_dir() or any(args.root.iterdir()):
        parser.error('--root must be a dedicated existing empty scratch directory')
    repo = SCRIPTS.parent.parent
    if any(args.artifacts.is_relative_to(path) or path.is_relative_to(args.artifacts) for path in (args.root, args.plugin, repo)):
        parser.error('--artifacts must be a new directory disjoint from session root, plugin and checkout')
    home = Path.home().resolve()
    if any(home.is_relative_to(path) or path == home or path in (args.root, args.plugin, repo)
           for path in args.runtime_dir):
        parser.error('--runtime-dir must be a trusted installation directory, not a home/repo/fixture')
    workspace = Path(args.workspace)
    if workspace == Path('.') or workspace.is_absolute() or '..' in workspace.parts or args.deadline_s <= 0:
        parser.error('workspace must be a nonempty repository-relative path and deadline must be positive')
    routes = list(dict.fromkeys(args.path or PATHS))
    if args.setup_only:
        routes = routes[:1]
    args.artifacts.mkdir(mode=0o700)
    chosen = [(route, *model_for(args, route)) for route in routes]
    document(args.artifacts / 'plan.json', {'original_clients': list(PATHS), 'paths': [
        {'route': route, 'client': client, 'version': version_for(client), 'model': model}
        for route, client, model in chosen], 'unit': args.unit, 'workspace': args.workspace,
        'instruction_digest': sha(instruction(args.unit)), 'deadline_s': args.deadline_s,
        'agy_auth': args.agy_auth, 'omp_auth': args.omp_auth, 'setup_only': args.setup_only})
    baseline = tree(args.plugin)
    results, received = {}, []
    for route, client, model in chosen:
        artifacts = args.artifacts / route
        artifacts.mkdir(mode=0o700)
        with tempfile.TemporaryDirectory(prefix='run-', dir=args.root) as scratch:
            result, text = run_path(args, client, model, bwrap, Path(scratch), artifacts, baseline,
                                    setup_only=args.setup_only)
        results[route] = result
        if text is not None:
            received.append(text)
    equal = len(received) >= 2 and all(text == received[0] for text in received[1:])
    integrity = all(state['plugin_unchanged'] and (not state.get('workspace_changed') or state.get('context_before_edit') is True)
                    for state in results.values())
    passed = len(results) == len(PATHS) == len(received) and equal and integrity
    report = {'h10_passed': passed, 'received_bytes_equal': equal if len(received) >= 2 else None,
              'paths': results}
    document(args.artifacts / 'report.json', report)
    print(json.dumps(report, indent=2))
    if args.setup_only:
        return 0 if integrity and all(state['classification'] == 'setup-only' for state in results.values()) else 1
    return 0 if integrity and all(state['classification'] == 'received' for state in results.values()) and (equal or len(results) == 1) else 1


if __name__ == '__main__':
    os.umask(0o077)
    try:
        raise SystemExit(main())
    except (Blocked, OSError) as exc:
        raise SystemExit(f'probe setup blocked: {exc}') from None
