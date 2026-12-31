# CLI Quickstart Example

A zero-manifest migration example using the everyday `ata` workflow: `ata start --old ... --new ... --build ...`, `ata diff`, and `ata --final`.

## Layout

- `src/old.py` — original Python CLI summarizing integer readings (refuses inputs outside `[-1_000_000_000, 1_000_000_000]`)
- `port/new.rs` — single-file Rust port compiled with `rustc`
- `inputs.jsonl` — plain CLI inputs (ATA auto-varies data values for variation and shrinking; wrap any element in `{"fixed": ...}` or `{"vary": ...}` to override)

## Run with `ata`

Copy the example to a scratch directory (with an isolated `ATA_AUTHORITY_DIR` outside the project so re-runs do not collide with `~/.local/share/ata`) and run:

```sh
DEMO="$(mktemp -d)"
export ATA_AUTHORITY_DIR="$(mktemp -d)"
cp -r examples/cli-quickstart/. "$DEMO/"
cd "$DEMO"

ata start \
  --old "python3 src/old.py" \
  --new "port/app" \
  --build "rustc new.rs -o app" \
  --inputs inputs.jsonl

ata diff
ata --final main
```

Both commands exit `0`:

- `ata diff` builds `port/app` and runs both `src/old.py` and `port/app` on the recorded inputs plus 100 auto-varied extra inputs, grouping and shrinking any differences (no sealed inputs run, and no verdict is recorded).
- `ata --final main` verifies baseline reproduction, builds and runs the port in an isolated temporary copy, executes sealed `multiply` batches with an OS random seed, scans for text copied from `src/old.py`, and records the final verdict.

## Next things to try

- **Watch shrinking:** change `port/new.rs` (for example, remove `.trim_matches([' ', '\t'])`) and run `ata diff` to see a minimal failing input.
- **Add a custom generator:** write a script that prints JSONL inputs, register it with `ata add "python3 gen.py" --as generator`, and re-run `ata --final main`.
- **Capture real CLI calls:** run `ata add --record -- <cmd>` (or without `-- <cmd>` for interactive runs) to record deduplicated inputs from actual invocations.

See [`crates/e2e/tests/cli/default_operations.rs`](../../crates/e2e/tests/cli/default_operations.rs) (`cli_quickstart_example_runs_zero_manifest_workflow`) for the automated test.
