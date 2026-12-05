# AGENTS.md

ATA (Anything To Anything) aims to be a comprehensive, ready-to-use migration product built
on an independent open standard ([ADR-023](docs/adr/023-product-scope.md)). The Rust runtime is
replaceable; its implementation choices must not leak into schemas, fixtures or wire formats.

Decide on the merits of a universal standard. rust-anything, where the idea came from, is the
first tool to be integrated, not a model for this project's design.

Proposed architecture ([ADR-023](docs/adr/023-product-scope.md),
[ADR-024](docs/adr/024-responsibilities.md)): independent tools and agents or harnesses
connect to ATA through the open standard. ATA combines shared migration infrastructure and
a minimal, closed verification kernel. Prefer the shipped capabilities and configuration;
allow independent use in other workflows through language-neutral interfaces, without an
SDK. Keep language-, technology- and migration-specific logic with the tools, never the
kernel. Measure success by the work ATA handles out of the box and how little code,
configuration and new vocabulary users need.

## Read first

1. [`docs/adr/`](docs/adr/): decisions and their reasons. Do not contradict an accepted decision;
   propose a revision for approval rather than treating a draft as approved.
2. [`CONTRIBUTING.md`](CONTRIBUTING.md): commit rules; `scripts/check-commits.sh` enforces them.
3. [`docs/pitfalls.md`](docs/pitfalls.md): mistakes already made here, each with its rule.
4. [`docs/STATUS.md`](docs/STATUS.md): what works and how it was checked.

`scripts/fetch-reference.sh` checks out rust-anything, the first tool to integrate, into
`.reference/rust-anything`.

Where present, `drivers/` holds language drivers speaking the engine–driver protocol and
`tools/` holds tool manifests (`ata-tool.json`) and operation commands. The runtime accesses
them through configuration and protocols, not as Cargo crates. These directories describe
this checkout's implementation, not architectural layers.

## Checks (all green before any commit)

```sh
cargo fmt --all --check
cargo lint            # alias: clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On branches containing the Python function driver or ADR index checker, also run the
corresponding checks:

```sh
python3 -m unittest discover -s drivers/python-function/tests -p 'test_*.py'
scripts/check-adr-index.sh
```

Update `docs/STATUS.md` when what works changes, and `docs/pitfalls.md` when you fix a mistake
worth not repeating.

## Code rules

- `clippy -D warnings` clean. `unsafe` is forbidden (workspace lints).
- No lifetimes in public APIs; public signatures take and return owned data.
- No async without an ADR.
- Every interface has an implementation-independent contract test, run against its
  embedded implementation and any remote implementation that exists.

## Layering

| Crate | May depend on |
| --- | --- |
| `types` | nothing in the workspace |
| `kernel`, `compare`, `store-fs`, `plugin-host`, `orchestrator`, `fake-plugin` | `types` only |
| `engine` (where present) | `types` only |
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
