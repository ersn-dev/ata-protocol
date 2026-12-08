"""Direct omp MCP route, not an ATA invocation. Uses omp's v19.4.9 native stdio bridge."""
from evidence import NAMES, SERVER
from launch import launcher


def configure(request, model, home, credential_names):
    agent = home / '.omp/agent'
    settings = home / 'probe.yml'  # JSON is valid YAML and is preserved in launch.json.
    config = agent / 'mcp.json'
    policy = {'mcp': {'shared': False}, 'tools': {'approval': {NAMES['omp']: 'allow'}}}
    args = ['-p', '--mode', 'json', '--model', model, '--cwd', str(request.root),
            '--config', str(settings), '--only-mcp', SERVER, '--tools', '', '--approval-mode', 'always-ask',
            '--no-context-files', '--no-rules', '--no-extensions', '--no-skills', '--no-lsp', '--no-pty',
            '--offline', '--no-title', '--no-session', '--no-prewalk', '--no-spotlight', '--no-judge',
            '--max-time', str(request.deadline), '--', request.instruction]
    return args, {config: request.servers(credential_names, type='stdio'), settings: policy}, {
        'PI_CODING_AGENT_DIR': str(agent), 'OMP_MCP_REQUIRE_READY': '1',
        'OMP_AUTH_BROKER_SNAPSHOT_TTL_MS': '0',
    }


if __name__ == '__main__':
    launcher('omp', configure)
