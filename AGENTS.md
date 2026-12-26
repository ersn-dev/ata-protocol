# AGENTS.md

ATA (Anything To Anything) aims to be a comprehensive, ready-to-use migration product built
on an independent open standard ([`docs/spec/architecture.md`](docs/spec/architecture.md)). The Rust
runtime is replaceable; its implementation choices must not leak into schemas, fixtures or wire
formats.

The current direction is #158 and ADR-032. Where an older ADR conflicts with it, follow ADR-032
and the issue you are working on.

Decide on the merits of a universal standard. `rust-anything`, where the idea came from, is a
reference to compare with, not a model for this project's design.

Architecture ([`docs/spec/architecture.md`](docs/spec/architecture.md)): independent tools and
agents or harnesses connect to ATA through the open standard. ATA combines shared migration
infrastructure and a minimal, closed verification kernel. Prefer shipped capabilities and
configuration; allow independent use in other workflows through language-neutral interfaces, without
an SDK. Keep language-, technology- and migration-specific logic with the tools, never the kernel.
A tool can be a maintained product or the manifest, data and scripts an agent writes for a single
migration; both use the same manifest and protocol. Measure success by the work ATA handles out of
the box and how little code, configuration and new vocabulary users need.

Reuse existing code and contracts. Keep local changes local; add a crate, abstraction or public
contract only when a concrete use requires it.

## Read first

Every session: this file, [`CONTRIBUTING.md`](CONTRIBUTING.md) (workflow, commit rules and
trailers; `scripts/check-commits.sh` enforces the mechanical ones), [`docs/pitfalls.md`](docs/pitfalls.md)
(mistakes already made here, each with its rule), and the radar below.

On demand, only what the task touches:

| Working on | Read |
| --- | --- |
| Product scope, kernel boundary, crate roles | [`docs/spec/architecture.md`](docs/spec/architecture.md) |
| Values, scenarios, observations, migration contracts | [`docs/spec/data-model.md`](docs/spec/data-model.md) |
| Manifests, operations, drivers, the runner, checkers, agent context | [`docs/spec/tool-protocol.md`](docs/spec/tool-protocol.md) |
| Store, sessions, approvals, recovery, trust | [`docs/spec/state-and-trust.md`](docs/spec/state-and-trust.md) |
| Comparison, gate, gate policy, hidden, kernel API | [`docs/spec/verification.md`](docs/spec/verification.md) |
| Why a rule exists, or changing one | [`docs/decisions.md`](docs/decisions.md) (`ADR-001`..`ADR-034`): do not contradict an accepted decision; propose a revision via a `type:arch` issue |
| What works and how it was checked | [`docs/STATUS.md`](docs/STATUS.md) |

## Project Radar (GitHub Issues)

Run these queries on cold start to see active work and what comes next:

```text
gh issue list --state open --label status:active
gh issue list --state open --label priority:urgent
gh issue list --state open --label priority:current
```

Canonical labels: type (`type:impl`, `type:arch`, `type:research`, `type:audit`, `type:probe`),
priority, `status:active`, and PR-only `trivial`. Issue templates under `.github/ISSUE_TEMPLATE/`
apply the matching `type:*` label automatically.

Each open issue carries at most one priority label, named for when it is done:

| Label | Meaning |
| --- | --- |
| `priority:urgent` | Before anything else: a correctness or trust-boundary bug, or the blocker of current work. At most 3, never blocked. |
| `priority:current` | Part of the current goal. |
| `priority:planned` | Queued for the next goal. |
| `priority:someday` | An idea that is not actively planned. |
| (none) | Not triaged yet. |

Record "X waits for Y" as a native GitHub issue dependency (*blocked by*), not as a label; it
shows on both issues. When urgent work is blocked, raise the blocker to `priority:urgent`.

`status:active` means an open pull request (draft included) closes or references the issue
(`Closes #N` / `Refs #N` in its body). Open a draft pull request when work starts. The `radar`
workflow derives `status:active` from open pull requests, removes radar labels from closed
issues, keeps one priority label per issue, and fails its weekly run on rule violations. Run
`python3 scripts/radar.py audit` locally to check the same rules.

Issue bodies hold living context (current state, scope, open questions). Use comments only for
decisions, milestones, and review summaries—never as session diaries. Read an issue with
`gh issue view <N> --comments` before starting work so decisions and review summaries in comments
are not missed. When an issue needs a
choice from the maintainer before or during the work, open its body with a **Decision needed**
section listing the options and which of them change the spec; the work waits for the answer.
Refer to code by symbol (`Tool::original`, `wire::terminate`), not by line number, which drifts.

`scripts/fetch-reference.sh` checks out `rust-anything`, the reference, into
`.reference/rust-anything`.

Built-in, language-neutral drivers live in the `ata-drivers` crate (`crates/drivers/`) and run as
host subcommands (`ata driver command`, `ata driver http-sequence`). The top-level `drivers/`
directory holds bidirectional language drivers outside the workspace, not compiled into `ata` and
vendored by tools, such as the Python function driver and its reference codecs.
`tools/` holds tool manifests (`ata-tool.json`) and operation commands. The runtime accesses them through
configuration and protocols, not as Cargo crates. These directories are not architectural layers;
language-specific implementations can be developed, shared and reused independently.

## Checks (all green before any commit)

Use the pinned Rust toolchain, Python 3.11 or newer, Go 1.22 or newer, and a maintained Node.js
release.
Run from the checkout:

```text
python scripts/check.py
```

Use `python3` or `py -3` where that is how Python is installed. On a platform not yet validated
with the full checks, run `python scripts/check.py core` for native core and store tests plus the
independent conformance check. No Bash is required. CI also runs `python scripts/check.py cross`
with the targets listed in the script installed.

Update `docs/STATUS.md` when what works changes, and `docs/pitfalls.md` when you fix a mistake
worth not repeating. Commit each self-contained logical slice as soon as it passes the checks
instead of bundling a multi-layer feature into one commit at the end (see [`CONTRIBUTING.md`](CONTRIBUTING.md)).

## Code rules

- `clippy -D warnings` clean. `unsafe` is forbidden (workspace lints).
- No lifetimes in public APIs; public signatures take and return owned data.
- No async without an accepted architecture decision ([`docs/decisions.md`](docs/decisions.md)).
- Test behavior through existing interfaces. Run the same implementation-independent contract
  tests against interchangeable implementations; do not add an interface for testing.
- Module and test layout follows the [ATA Rust Module & Test Standard](CONTRIBUTING.md#ata-rust-module--test-standard):
  no `mod.rs` (`gate.rs` + `gate/`); no single-file `src/` folders; at most one folder level
  below `src/`; `//!` crate map in every `lib.rs`/`main.rs` and a one-sentence `//!`
  responsibility in every module; sizes are soft guidance; small private unit tests stay inline
  as `#[cfg(test)] mod tests`, never `src/**/tests.rs`; integration tests live in
  `tests/conformance/`, `tests/contract/` or `e2e` (one file per e2e target; a folder only for
  many scenario files, as `tests/cli/`).
- `cli` and `mcp` never copy business logic; they wrap `Runtime` methods.

## Existing workspace dependencies

| Crate | May depend on |
| --- | --- |
| `types` | nothing in the workspace |
| `kernel`, `host` | `types` only |
| `drivers` | `types`, `host` |
| `runtime` | `types`, `kernel`, `host` |
| `cli` | `types`, `host`, `drivers`, `runtime` |
| `mcp` | `types`, `runtime` |
| `e2e` | nothing; its tests use any crate as dev-dependencies |
| `testkit` (dev-only) | `types` only; installs the draft-tool fixture and builds the workspace binaries for end-to-end tests |

`scripts/check.py` enforces this table. Add a dependency when code first uses it (Cargo warns on
unused ones), and only along this table. Dev-dependencies may also use `testkit` and the crate a
test exercises.

Rules at existing block boundaries:

1. Only serializable, owned data crosses an interface: no references, closures or kernel internals.
2. Calls are coarse-grained: a whole case list, not a single value.
3. Blocks share no state; the kernel is the sole owner of state.

## Invariants (never bypass, in any mode or block)

- Only the kernel writes migration state.
- A unit becomes `verified` only through the gate event.
- Agents and tools may propose decisions and migration contract changes; only the user approves
  them, one by one or in advance by a decision mode that only the user can set (ADR-034). Every
  report says what was accepted without the user.
- The kernel knows no language, domain or execution shape; that knowledge lives in tools and
  their components.
- Only the kernel partitions scenarios into visible and hidden; external checkers add
  evidence but never clear a mismatch the kernel found.

## Spec work

- Schemas are hand-written JSON Schema; Rust types follow them, never the reverse.
- Conformance tests are language-independent JSON fixtures.
- The founding draft is input, not the spec; the spec changes only through accepted architecture decisions (`type:arch` issue, recorded in [`docs/decisions.md`](docs/decisions.md)).
- Use `x-` for experimental extensions to an existing format. A key the kernel or the shipped
  workflow depends on cannot stay `x-`: promote it to a first-class name or remove it.
  Tool-specific additions use the tool's own namespaces (driver `slots`, `tool:<name>` in agent
  context, checker names), not `x-`.
