# AGENTS.md

ATA (Anything To Anything) aims to be a comprehensive, ready-to-use migration product built
on an independent open standard ([ADR-023](docs/adr/023-product-scope.md)). The Rust runtime is
replaceable; its implementation choices must not leak into schemas, fixtures or wire formats.

Decide on the merits of a universal standard. rust-anything, where the idea came from, is the
first tool to be integrated, not a model for this project's design.

Architecture ([ADR-023](docs/adr/023-product-scope.md),
[ADR-024](docs/adr/024-responsibilities.md)): independent tools and agents or harnesses
connect to ATA through the open standard. ATA combines shared migration infrastructure and
a minimal, closed verification kernel. Prefer the shipped capabilities and configuration;
allow independent use in other workflows through language-neutral interfaces, without an
SDK. Keep language-, technology- and migration-specific logic with the tools, never the
kernel. A tool can be a maintained product or the manifest, data and few scripts an agent
writes for a single migration; both use the same manifest and protocol, and a step beyond the
defaults extends the same files. Measure success by the work ATA handles out of the box and
how little code, configuration and new vocabulary users need.

Reuse existing code and contracts. Keep local changes local; add a crate, abstraction or
public contract only when a concrete use requires it.

## Read first

1. [`docs/adr/`](docs/adr/): decisions and their reasons. Do not contradict an accepted decision;
   propose a revision for approval rather than treating a draft as approved.
2. [`CONTRIBUTING.md`](CONTRIBUTING.md): commit rules; `scripts/check-commits.sh` enforces them.
3. [`docs/pitfalls.md`](docs/pitfalls.md): mistakes already made here, each with its rule.
4. [`docs/STATUS.md`](docs/STATUS.md): what works and how it was checked.

`scripts/fetch-reference.sh` checks out rust-anything, the first tool to integrate, into
`.reference/rust-anything`.

Where present, `drivers/` holds implementations of the engine–driver protocol, including
the reusable Python function driver and its reference codecs. `tools/` holds tool manifests
(`ata-tool.json`) and operation commands. The runtime accesses them through configuration
and protocols, not as Cargo crates. These directories are not architectural layers;
language-specific implementations can be developed, shared and reused independently.

## Checks (all green before any commit)

Use the pinned Rust toolchain, Python 3.11 or newer, and a maintained Node.js release.
Run from the checkout:

```text
python scripts/check.py
```

Use `python3` or `py -3` where that is how Python is installed. On a platform not yet
validated with the full checks, run `python scripts/check.py core` for native core and
store tests plus the independent conformance check. No Bash is required. CI also runs
`python scripts/check.py cross` with the targets listed in the script installed.

Update `docs/STATUS.md` when what works changes, and `docs/pitfalls.md` when you fix a mistake
worth not repeating.

## Code rules

- `clippy -D warnings` clean. `unsafe` is forbidden (workspace lints).
- No lifetimes in public APIs; public signatures take and return owned data.
- No async without an ADR.
- Test behavior through existing interfaces. Run the same implementation-independent
  contract tests against interchangeable implementations; do not add an interface for testing.

## Existing workspace dependencies

| Crate | May depend on |
| --- | --- |
| `types` | nothing in the workspace |
| `kernel`, `compare`, `store-fs`, `orchestrator`, `engine` | `types` only |
| `runtime`, `cli`, `mcp` (front-ends) | any crate; they are the only wiring points |
| `testkit` (dev-only) | any crate; installs the draft-tool fixture and builds the fake agent for end-to-end tests |

Add a dependency when code first uses it (Cargo warns on unused ones), and only along this table.
Dev-dependencies may also use `testkit` and the crate a test exercises (`orchestrator` tests
against `runtime`).

Rules at existing block boundaries:

1. Only serializable, owned data crosses an interface: no references, closures or kernel internals.
2. Calls are coarse-grained: a whole case list, not a single value.
3. Blocks share no state; the kernel is the sole owner of state.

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
- Use `x-` for experimental extensions to an existing format.
