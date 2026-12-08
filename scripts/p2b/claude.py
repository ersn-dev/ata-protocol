"""Claude Code subscription launcher; CLI flags: https://code.claude.com/docs/en/cli-reference"""
from evidence import NAMES
from launch import launcher


def configure(request, model, home, credential_names):
    config = home / 'mcp.json'
    args = ['--print', '--output-format', 'stream-json', '--verbose', '--model', model,
            '--restricted', '--no-chrome', '--disable-slash-commands', '--no-session-persistence',
            '--strict-mcp-config', '--mcp-config', str(config), '--tools', '',
            '--permission-mode', 'dontAsk', '--permission-prompts', 'none',
            '--allowedTools', NAMES['claude'], '--', request.instruction]
    return args, {config: request.servers(credential_names, type='stdio')}, {
        'CLAUDE_CONFIG_DIR': str(home / '.claude'), 'DISABLE_AUTOUPDATER': '1',
        'ENABLE_TOOL_SEARCH': 'false', 'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1',
    }


if __name__ == '__main__':
    launcher('claude', configure)
