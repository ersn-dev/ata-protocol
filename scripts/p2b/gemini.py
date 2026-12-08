"""Gemini CLI 0.72.1 adapter; settings schema is pinned to the public v0.72.1 tag."""
from evidence import NAMES
from launch import launcher


def configure(request, model, home, credential_names):
    settings, empty = home / '.gemini/settings.json', home / 'empty.json'
    config = request.servers(credential_names)
    config.update(general={'enableAutoUpdate': False, 'enableAutoUpdateNotification': False},
                  tools={'core': [], 'allowed': [NAMES['gemini']]},
                  security={'auth': {'selectedType': 'gemini-api-key'}, 'folderTrust': {'enabled': False}},
                  advanced={'ignoreLocalEnv': True}, telemetry={'enabled': False},
                  experimental={'adk': {'agentSessionNoninteractiveEnabled': False}, 'contextManagement': False})
    args = ['--prompt', request.instruction, '--model', model, '--approval-mode', 'default',
            '--output-format', 'stream-json']
    return args, {settings: config, empty: {}}, {'GEMINI_CLI_SYSTEM_DEFAULTS_PATH': str(empty),
                                               'GEMINI_CLI_SYSTEM_SETTINGS_PATH': str(empty)}


if __name__ == '__main__':
    launcher('gemini', configure)
