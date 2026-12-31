# Manifest & Custom Checker Example

Reach for a hand-written `ata-manifest.json` when two bare commands are not enough. Here, zero-manifest `ata start --old ... --new ...` could already share `data/rates.txt` (`--shared`) and observe changed files, so what motivates a hand-written manifest is adding a custom static checker (`checker.py`, protocol `checker-request:0`) under `targets.rust.checkers` that forbids `unsafe` in `target/new.rs` — and scoping file observation explicitly with `run_files`, `shared_files`, and `output_files` (`receipt.txt`).

It uses only shipped host capabilities — no vendored drivers and no custom `discover`/`prepare` scripts:

- `ata operation discover` (default)
- `ata operation prepare` (default, compiling `new.rs` with `rustc` and binding `app` + `source`)
- `ata driver command` (with `run_files`, `shared_files`, and `output_files`)

## Layout

- `ata-manifest.json` — manifest
- `checker.py` — custom `checker-request:0` static checker
- `pools/main.jsonl` — `scenario:0` records for `ata driver command`
- `project/src/old.py` — original Python program reading `data/rates.txt` and writing `receipt.txt`
- `project/data/rates.txt` — shared data file given to both sides
- `project/target/new.rs` — single-file Rust port

## Run with `ata`

Copy `project/` and the manifest files into a scratch directory (with an isolated `ATA_AUTHORITY_DIR` outside the project) and run `ata start --manifest`:

```sh
DEMO="$(mktemp -d)"
export ATA_AUTHORITY_DIR="$(mktemp -d)"
cp -r examples/manifest-checker/project/. "$DEMO/"
mkdir -p "$DEMO/tool"
cp -r examples/manifest-checker/ata-manifest.json \
      examples/manifest-checker/checker.py \
      examples/manifest-checker/pools \
      "$DEMO/tool/"
cd "$DEMO"

ata start --manifest tool/ata-manifest.json --workspace target
ata diff
ata --final rates
```

`ata --final rates` verifies baseline reproduction, builds and runs `target/new.rs` in an isolated copy with `data/rates.txt`, runs a sealed batch, performs the copy scan, executes `checker.py` (`no-unsafe`), and exits `0`. Adding an `unsafe` block to `target/new.rs` causes `ata --final rates` to exit `1` with a checker failure.

> [!TIP]
> `ata start` pins a snapshot of the manifest directory in `.ata/objects`. After editing `tool/ata-manifest.json` or `tool/checker.py`, run `ata snapshot` in your own terminal so the session picks up the changes.

See [docs/manifests.md](../../docs/manifests.md) for the full manifest guide and [`crates/e2e/tests/cli/default_operations.rs`](../../crates/e2e/tests/cli/default_operations.rs) (`manifest_checker_example_gates_with_default_operations_and_checker`) for the automated test.
