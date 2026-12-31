# Examples

Three runnable migrations showing when to stay zero-manifest and when to reach for a hand-written `ata-manifest.json`.

| Example | When to run it | Shows |
| --- | --- | --- |
| [`cli-quickstart/`](cli-quickstart/) | Everyday CLI port (start here) | Zero-manifest `ata start --old ... --new ... --build ...`, auto-varied inputs, shrinking in `ata diff`, and `ata --final` |
| [`manifest-checker/`](manifest-checker/) | CLI port needing custom lint/static checks or explicit manifest file bindings | Project-local `ata-manifest.json` (`--manifest`), default `discover`/`prepare`, `shared_files`, `output_files`, and a `checker-request:0` static check (`no-unsafe`) |
| [`http-service/`](http-service/) | Stateful multi-step HTTP service with intentional behavior changes | `ata driver http-sequence`, scenario bindings (`{draft}`), and a migration contract (`match-type` + `must-change`) |

## Prerequisites

- `ata` built and on `PATH` (for example `cargo build --release` and add `target/release` to `PATH`)
- `python3`
- `rustc` (for `cli-quickstart/` and `manifest-checker/`)

Run commands from the repository root. Each example's README copies files into a fresh directory so `.ata/` and generated files stay outside the repo.

## Avoiding authority collisions on re-runs

By default, ATA stores local authority state under `~/.local/share/ata`. When running an example more than once or testing variations, isolate both the working directory and the authority directory:

```sh
DEMO="$(mktemp -d)"
export ATA_AUTHORITY_DIR="$(mktemp -d)"
```

Keep `ATA_AUTHORITY_DIR` outside the project directory (never inside `.ata/`).

## Quick start

Each example's README has the full walkthrough; the entry command for each is:

- **`cli-quickstart/`:** `cp -r examples/cli-quickstart/. "$DEMO/" && cd "$DEMO" && ata start --old "python3 src/old.py" --new "port/app" --build "rustc new.rs -o app" --inputs inputs.jsonl`
- **`manifest-checker/`:** see [`manifest-checker/README.md`](manifest-checker/README.md) (`ata start --manifest tool/ata-manifest.json --workspace target`)
- **`http-service/`:** see [`http-service/README.md`](http-service/README.md) (`stage.py`, `ata start --manifest http-service --workspace migrated`, and `ata propose`/`ata decide`)

## Going further

- Writing your own `ata-manifest.json`, drivers, inputs, or checkers: [docs/manifests.md](../docs/manifests.md)
- Agent workflow and MCP usage: [docs/agents.md](../docs/agents.md)
- All three examples are verified in CI under [`crates/e2e/tests/cli/`](../crates/e2e/tests/cli/):
  - `default_operations.rs` — `cli_quickstart_example_runs_zero_manifest_workflow` and `manifest_checker_example_gates_with_default_operations_and_checker`
  - `http_sequence_driver.rs` — `http_service_example_runs_with_ata_cli`
