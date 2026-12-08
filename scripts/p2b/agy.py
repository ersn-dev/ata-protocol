"""Antigravity 1.5.26 adapter: https://antigravity.google/docs/cli/headless/"""
import os
from pathlib import Path

from evidence import SERVER
from launch import Blocked, launcher


MODEL = 'gemini-4-hydrogen-low'


def auth_binds():
    configured = os.environ.get('ATA_P2B_AGY_TOKEN')
    token = Path(configured) if configured else Path.home() / '.gemini/antigravity-cli/antigravity-oauth-token'
    if not token.is_file():
        raise Blocked('No file-backed Antigravity OAuth token; sign in with agy first')
    return [token.resolve()]


def auth_environment():
    return {'ATA_P2B_AGY_TOKEN': str(auth_binds()[0])}


def configure(request, model, home, credential_names):
    config = home / '.gemini/config/mcp_config.json'
    settings = home / '.gemini/antigravity-cli/settings.json'
    if 'ATA_P2B_AGY_TOKEN' in credential_names:
        token_link = home / '.gemini/antigravity-cli/antigravity-oauth-token'
        token_link.parent.mkdir(parents=True, exist_ok=True)
        if not token_link.exists():
            token_link.symlink_to(auth_binds()[0])
    auth = {'modelProvider': 'gemini'} if 'GEMINI_API_KEY' in credential_names else {}
    policy = dict(agentMode='', toolPermission='request-review', allowNonWorkspaceAccess=False,
                  trustedWorkspaces=[str(request.root)], useG1Credits=False,
                  permissions={'allow': [f'mcp({SERVER}/ata_context)'],
                               'deny': ['read_file(*)', 'write_file(*)', 'command(*)', 'read_url(*)',
                                        'execute_url(*)', 'download_url(*)']}, **auth)
    args = ['--print', request.instruction, '--model', model, '--disable-slash-commands',
            '--output-format', 'stream-json', '--print-timeout', f'{request.deadline}s',
            '--log-file', str(home / 'agy.log')]
    return args, {config: request.servers(credential_names, tools={'ata_context': {'eager': True}}),
                  settings: policy}, {}


if __name__ == '__main__':
    launcher('agy', configure)
