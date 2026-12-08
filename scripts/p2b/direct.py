"""Start omp against ATA MCP directly, without passing an agent invocation to ATA."""
import argparse
import json
import os
from pathlib import Path

from launch import DELIVERY, Blocked, Request, instruction, invoke, locate
from omp import configure


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--unit', required=True)
    parser.add_argument('--workspace', required=True)
    parser.add_argument('--mcp', required=True, type=Path)
    parser.add_argument('--model', required=True)
    parser.add_argument('--binary', type=Path)
    parser.add_argument('--artifacts', required=True, type=Path)
    parser.add_argument('--deadline-s', type=int, default=300)
    args = parser.parse_args()
    root = Path.cwd().resolve()
    artifacts = args.artifacts.resolve(strict=True)
    plugin = os.environ.get('ATA_PLUGIN_PATH')
    if artifacts.is_relative_to(root) or (plugin and artifacts.is_relative_to(Path(plugin).resolve())):
        raise Blocked('omp artifacts must be outside the repository and plugin')
    if not args.mcp.is_absolute():
        parser.error('--mcp must be an absolute executable path')
    request = Request.decode(dict(format='ata.agent-invoke/0', unit=args.unit, workspace=args.workspace,
                                  instruction=instruction(args.unit), deadline_s=args.deadline_s,
                                  mcp={'command': [str(args.mcp)], 'cwd': '.',
                                       'env': {DELIVERY: str(artifacts / 'delivery.jsonl')}}), root)
    result = invoke('omp', args.model, args.binary.resolve() if args.binary else locate('omp'),
                    request, artifacts, configure)
    print(json.dumps(result))
    return 0 if result['outcome'] == 'finished' else 1


if __name__ == '__main__':
    os.umask(0o077)
    try:
        raise SystemExit(main())
    except (Blocked, ValueError, OSError) as exc:
        raise SystemExit(f'omp: {exc}' if isinstance(exc, Blocked) else f'omp setup failed ({type(exc).__name__})') from None
