# CLI Quickstart Example

A zero-manifest migration example using the daily `ata` workflow: `ata start --old ... --new ... --build ...`, `ata diff`, and `ata --final`.

## Layout

- `src/old.py` — original Python CLI summarizing integer readings (refuses inputs outside `[-1_000_000_000, 1_000_000_000]`)
- `port/new.rs` — single-file Rust port compiled with `rustc`
- `inputs.jsonl` — sample inputs with `{"vary": ...}` marks for variation and shrinking

## Run with `ata`

Copy the example to a scratch directory (so `.ata/` and `ata/` are created outside the repo) and run:

```sh
cp -r examples/cli-quickstart /tmp/cli-quickstart-demo
cd /tmp/cli-quickstart-demo

ata start \
  --old "python3 src/old.py" \
  --new "port/app" \
  --build "rustc new.rs -o app" \
  --inputs inputs.jsonl

ata diff
ata --final main
```

Both `ata diff` and `ata --final main` exit `0`. To see `ata diff` shrink a difference, change `new.rs` (for example, remove `.trim_matches([' ', '\t'])`) and run `ata diff` again.
