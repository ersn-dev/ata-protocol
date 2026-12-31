# AGENTS.md

ATA (Anything To Anything) is a migration toolbox and independent behavior-verification judge for coding agents, built on an open, language-neutral standard ([`docs/spec/`](docs/spec/)). Users and agents use it out of the box, or extend it with custom manifests, drivers, checkers, and generators in any language with no SDK.

Where an older ADR conflicts with the current direction, follow [ADR-032](docs/decisions.md#adr-032). Keep language-, technology-, and migration-specific logic in manifests, data, scripts, and drivers—never in the kernel.

## Read on demand

| Working on | Read |
| --- | --- |
| Workflow, commits, Rust module & test layout | [`CONTRIBUTING.md`](CONTRIBUTING.md) |
| Mistakes already made here | [`docs/pitfalls.md`](docs/pitfalls.md) |
| What works and how it was checked | [`docs/STATUS.md`](docs/STATUS.md) |
| Accepted decisions (`ADR-001`..`ADR-035`) | [`docs/decisions.md`](docs/decisions.md) |
| Normative standard (architecture, data model, tool protocol, state/trust, verification) | [`docs/spec/`](docs/spec/README.md) |

## Checks and code rules

Run `python3 scripts/check.py` (`core` for platform-independent crates + JS conformance; `cross` for cross-target clippy) before committing. CI also runs `scripts/check-commits.sh`.

- `clippy -D warnings` clean; `unsafe` is forbidden (workspace lints).
- No lifetimes in public APIs; public signatures take and return owned data.
- No async without an accepted decision in [`docs/decisions.md`](docs/decisions.md).
- Test behavior through existing interfaces; follow [`CONTRIBUTING.md`](CONTRIBUTING.md#ata-rust-module--test-standard) for module and test layout.
- `cli` and `mcp` never copy business logic; they wrap `ata_runtime::Runtime` methods.

## Workspace dependencies

| Crate | May depend on |
| --- | --- |
| `types` | nothing in the workspace |
| `kernel`, `host` | `types` only |
| `drivers` | `types`, `host` |
| `runtime` | `types`, `kernel`, `host` |
| `cli` | `types`, `host`, `drivers`, `runtime` |
| `mcp` | `types`, `runtime` |
| `e2e` | nothing; tests use any crate as dev-dependencies |
| `testkit` (dev-only) | `types` only; test fixtures and workspace binaries for e2e tests |

`scripts/check.py` enforces this table. Rules at block boundaries:

1. Only serializable, owned data crosses an interface (no references, closures, or kernel internals).
2. Calls are coarse-grained (a whole case list, not a single value).
3. Blocks share no state; the kernel is the sole owner of state.

## Invariants (never bypass)

- Only the kernel writes migration state.
- A unit becomes `verified` only through the gate event.
- Agents and manifest commands may propose decisions and contract changes; only the user approves them (or a decision mode only the user can set, [ADR-034](docs/decisions.md#adr-034)). Every report says what was accepted without the user.
- The kernel knows no language, domain, or execution shape; that lives in a migration's manifest and components.
- Only the kernel partitions scenarios into visible and hidden; external checkers add evidence but never clear a mismatch the kernel found.

## Spec and schema rules

- Hand-written JSON Schema comes first; Rust types follow schemas, never the reverse.
- Conformance tests are language-independent JSON fixtures under `conformance/`.
- Use `x-` only for experimental extensions (never for keys the kernel or shipped workflow depends on; manifest-specific names belong in driver `slots` or checker names). Spec changes go through an accepted `type:arch` issue recorded in [`docs/decisions.md`](docs/decisions.md).
