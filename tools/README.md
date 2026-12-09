# Tools

Tool manifests (`ata-tool.json`), operation scripts, and prototype fixtures. These directories
are accessed through manifest discovery and protocol commands, not as Cargo crates.

| Directory | Kind | Purpose |
| --- | --- | --- |
| [`http-drafts`](http-drafts/) | Reference integration | Multi-step stateful HTTP service tool (P4) using `drivers/http-sequence`, `must-change`/`out-of-scope` contracts, and frozen ports (`k`, `p1`–`p6`). |
| [`textkit-pyo3`](textkit-pyo3/) | Reference integration | Integration for `rust-anything`'s PyO3 port of five `textkit` functions (P1a) using `drivers/python-function`. |
| [`p1b-behaviors`](p1b-behaviors/) | Prototype fixture | P1b fixture covering error semantics, mutable args/kwargs/`stdout`, local dependency binding, nested ordered maps, `may-differ`, and zero-baseline `new-requirement`. |
| [`h11-calc`](h11-calc/) | Prototype fixture | P2a/H11 fixture exercising pluggable `components.engines`, `plan`, `port_artifact` binding, and `x-attempt-log` dishonest-engine negative controls. |
| [`h12-calendar`](h12-calendar/) | Prototype fixture | P2a/H12 fixture sharing `drivers/python-function` with a calendar codec. |
| [`h12-ledger`](h12-ledger/) | Prototype fixture | P2a/H12 fixture sharing `drivers/python-function` with a ledger/decimal codec and rounding-boundary scope. |
| [`h12-harness`](h12-harness/) | Test harness | Multi-session runner (`run.py`) driving `h12-calendar` and `h12-ledger` sequentially and concurrently through `ata` (not an installable tool manifest). |
