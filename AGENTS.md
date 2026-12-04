# AGENTS.md

This repository builds a language-neutral standard for migrating code between languages with
proven behavior: the **spec** is the product; this Rust workspace is one replaceable
implementation of it. Nothing Rust-specific may leak into schemas, fixtures or wire formats.

Decide on the merits of a universal standard. rust-anything, where the idea came from, is the
first plugin to be adapted to it (roadmap stage 2), not a model for this project's design.

Keep the kernel minimal and fixed (ADR-012). Build every other part as the smallest thing that
works today, with room to grow: a minimum rather than an exact limit, a versioned schema, an
`x-` extension point, a block behind an interface. Later needs then extend a part instead of
replacing it.

## Read first

1. [`docs/adr/`](docs/adr/): decisions and their reasons. Do not contradict one; propose a new ADR.
2. [`CONTRIBUTING.md`](CONTRIBUTING.md): commit rules; `scripts/check-commits.sh` enforces them.
3. [`docs/pitfalls.md`](docs/pitfalls.md): mistakes already made here, each with its rule.
4. [`docs/STATUS.md`](docs/STATUS.md): what works and how it was checked.

`scripts/fetch-reference.sh` checks out rust-anything, the first plugin to adapt, into
`.reference/rust-anything`.

## Checks (all green before any commit)

```sh
cargo fmt --all --check
cargo lint            # alias: clippy --workspace --all-targets -- -D warnings
cargo test --workspace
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
| `runtime`, `cli`, `mcp` (front-ends) | any crate; they are the only wiring points |
| `testkit` (dev-only) | any crate; builds the fake plugin and agent for end-to-end tests |

Add a dependency when code first uses it (Cargo warns on unused ones), and only along this table.

Block interface rules:

1. Only serializable, owned data crosses an interface: no references, closures or kernel internals.
2. Calls are coarse-grained: a whole case list, not a single value.
3. Blocks share no state; the kernel is the sole owner of state.
4. Dependencies point one way: blocks depend on `types` only.

## Invariants (never bypass, in any mode or block)

- Only the kernel writes migration state.
- A unit becomes `verified` only through the gate event.
- Agents may propose `accept` / `re-record` / `add-rule`; only the user approves them.
- The kernel knows no source or target language; language knowledge lives in plugins.

## Spec work

- Schemas are hand-written JSON Schema; Rust types follow them, never the reverse.
- Conformance tests are language-independent JSON fixtures.
- The founding draft is input, not the spec; the spec changes only through ADRs.
- New ideas start in the `x-` namespace.
