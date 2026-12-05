# AGENTS.md

This repository builds ATA (Anything To Anything): an open standard for migrating code between
languages and frameworks with proven behavior, and its reference runtime (ADR-023). The standard
(ADRs, hand-written JSON Schemas, language-independent conformance fixtures) is the product;
this Rust workspace is one replaceable implementation of it. Nothing Rust-specific may leak into
schemas, fixtures or wire formats, and the standard never depends on conveniences of this runtime.

Decide on the merits of a universal standard. rust-anything, where the idea came from, is the
first tool to be integrated, not a model for this project's design.

Architecture in one paragraph (ADR-024 to ADR-027): the **kernel** is the closed verification
authority and knows no domain and no execution shape; the **Scenario Engine** records and
replays through drivers; the **workflow** is a replaceable default recipe. A **tool** is a
manifest-defined unit offering operations (`discover`, `prepare`, optional `context`,
`diagnose`, `plan`, `switch`) and evidence components (drivers, generators, verifiers); each
operation is `default`, `refine` or `own`, and is a command reading JSON on stdin. Extensions
stay in the tool's scope; ATA installs nothing. Scenarios come from many producers; only the
kernel partitions held-out cases. A user-approved migration contract states what is preserved,
may differ, must change, is new or out of scope.

Keep the kernel minimal and closed. Build every other part as the smallest thing that works
today, with room to grow: a minimum rather than an exact limit, a versioned schema, an `x-`
extension point, a boundary that takes and returns owned data. Promote an internal boundary to a
public contract only when a second implementation or an independent author needs it. Measure
success by the code a tool author does not have to write.

## Read first

1. [`docs/adr/`](docs/adr/): decisions and their reasons. Do not contradict one; propose a new ADR.
2. [`CONTRIBUTING.md`](CONTRIBUTING.md): commit rules; `scripts/check-commits.sh` enforces them.
3. [`docs/pitfalls.md`](docs/pitfalls.md): mistakes already made here, each with its rule.
4. [`docs/STATUS.md`](docs/STATUS.md): what works and how it was checked.

`scripts/fetch-reference.sh` checks out rust-anything, the first tool to integrate, into
`.reference/rust-anything`.

Outside the Cargo workspace, `drivers/` holds language drivers (one directory each, speaking the
engine–driver protocol) and `tools/` holds tools (an `ata-tool.json` manifest plus its operation
commands). The runtime reaches both only through manifests and that protocol, never as crates.

## Checks (all green before any commit)

```sh
cargo fmt --all --check
cargo lint            # alias: clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 -m unittest discover -s drivers/python-function/tests -p 'test_*.py'
scripts/check-adr-index.sh
```

Update `docs/STATUS.md` when what works changes, and `docs/pitfalls.md` when you fix a mistake
worth not repeating.

## Code rules

- `clippy -D warnings` clean. `unsafe` is forbidden (workspace lints).
- No lifetimes in public APIs; public signatures take and return owned data.
- No async without an ADR.
- Every interface has an implementation-independent contract test, run against both the
  embedded and any `Remote…` implementation.

## Layering

| Crate | May depend on |
| --- | --- |
| `types` | nothing in the workspace |
| `kernel`, `compare`, `store-fs`, `plugin-host`, `orchestrator`, `fake-plugin` | `types` only |
| `engine` | `types` only |
| `runtime`, `cli`, `mcp` (front-ends) | any crate; they are the only wiring points |
| `testkit` (dev-only) | any crate; builds the fake plugin and agent for end-to-end tests |

Add a dependency when code first uses it (Cargo warns on unused ones), and only along this table.
Dev-dependencies may also use `testkit` and the crate a test exercises (`fake-plugin` tests
against `plugin-host`, `orchestrator` tests against `runtime`).

Block interface rules:

1. Only serializable, owned data crosses an interface: no references, closures or kernel internals.
2. Calls are coarse-grained: a whole case list, not a single value.
3. Blocks share no state; the kernel is the sole owner of state.
4. Dependencies point one way: blocks depend on `types` only.

## Invariants (never bypass, in any mode or block)

- Only the kernel writes migration state.
- A unit becomes `verified` only through the gate event.
- Agents and tools may propose decisions and contract changes; only the user approves them.
- The kernel knows no language, domain or execution shape; that knowledge lives in tools and
  their components.
- Only the kernel partitions scenarios into visible and held-out; external verifiers add
  evidence but never clear a mismatch the kernel found.

## Spec work

- Schemas are hand-written JSON Schema; Rust types follow them, never the reverse.
- Conformance tests are language-independent JSON fixtures.
- The founding draft is input, not the spec; the spec changes only through ADRs.
- New ideas start in the `x-` namespace.
