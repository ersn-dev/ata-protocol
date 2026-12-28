# Manifest & Custom Checker Example

A hand-written `ata-tool.json` manifest using only shipped host capabilities — no vendored drivers and no custom `discover`/`prepare` scripts:

- `ata operation discover` (default)
- `ata operation prepare` (default, compiling `new.rs` with `rustc` and binding `app` + `source`)
- `ata driver command` (with `run_files`, `shared_files`, and `output_files`)
- a custom static checker (`checker.py`, protocol `checker-request:0`) under `targets.rust.checkers` that forbids `unsafe` in the target Rust source

## Layout

- `ata-tool.json` — tool manifest
- `checker.py` — custom `checker-request:0` static checker
- `pools/main.jsonl` — `scenario:0` records for `ata driver command`
- `project/src/old.py` — original Python program reading `data/rates.txt` and writing `receipt.txt`
- `project/data/rates.txt` — shared data file given to both sides
- `project/target/new.rs` — single-file Rust port

## Run with `ata`

Copy `project/` and the tool files into a scratch directory and run `ata start --manifest`:

```sh
cp -r examples/manifest-checker/project /tmp/manifest-checker-demo
mkdir -p /tmp/manifest-checker-demo/tool
cp -r examples/manifest-checker/ata-tool.json \
      examples/manifest-checker/checker.py \
      examples/manifest-checker/pools \
      /tmp/manifest-checker-demo/tool/
cd /tmp/manifest-checker-demo

ata start --manifest tool/ata-tool.json --workspace target
ata diff
ata --final rates
```

`ata --final rates` builds `target/new.rs`, runs recorded and sealed scenarios against both sides, runs `checker.py` (`no-unsafe`), and exits `0`. Adding an `unsafe` block to `target/new.rs` causes `ata --final rates` to exit `1` with a checker failure.
