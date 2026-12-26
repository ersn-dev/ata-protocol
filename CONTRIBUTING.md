# Contributing

Read [`AGENTS.md`](AGENTS.md) first: it holds the checks, code rules and invariants. This file
holds the workflow, commit and pull request rules. `scripts/check-commits.sh <range>` enforces
the mechanical commit rules and CI runs it on every pull request.

## What to contribute

ATA is only as general as the migrations people try with it, so work outside this repository
counts as much as work inside it.

| You want to… | Where it lives | Start with |
| --- | --- | --- |
| Migrate a project and report what was missing | Your project, with your agent client | [Migrating one project today](README.md#migrating-one-project-today); open an issue for each friction point |
| Build an *X Anything* tool | Your own repository | [Writing a tool](tools/README.md#writing-a-tool) |
| Support a language or runtime | A driver in your repository or tool (`drivers/` holds reference examples) | The [driver protocol](docs/spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018) and [`drivers/python-function/`](drivers/python-function/) |
| Add a check such as a type checker or linter | A checker in your tool | `targets.<R>.checkers` in [Writing a tool](tools/README.md#6-optional-guide-the-agent-and-add-checks) |
| Improve the runtime, kernel, or standard | This repository | Issues labeled `priority:current` or `priority:planned`, then the workflow below |

A driver or checker proposed for this repository should be reusable beyond one migration and
come with its own tests. Changes to what the kernel accepts as evidence are spec changes and
follow the RFC tier below.

## Questions and ideas

Use [Discussions](https://github.com/ersn-dev/ata-protocol/discussions) for anything that is not
yet a unit of work: questions go to Q&A, early proposals to Ideas, and tools, drivers, or
migrations built with ATA to Show and tell. An idea becomes an issue once it has a concrete scope
and someone to pick it up. Report security vulnerabilities privately as described in
[`SECURITY.md`](SECURITY.md).

## Workflow

ATA uses an adaptive 3-tier workflow:

1. **Trivial:** typos, formatting, or small isolated cleanups with no behavioral or spec impact.
   Open a pull request directly with the `trivial` label (no GitHub Issue required).
2. **Standard:** feature work, bug fixes, tests, or refactoring within existing contracts.
   Open or claim a GitHub Issue, then open a pull request referencing it.
3. **Spec / Architecture:** any change to `docs/spec/`, `schemas/`, `conformance/`, or system
   invariants. Open an RFC GitHub Issue with the `type:arch` label, obtain explicit maintainer
   approval, and land the pull request updating `docs/spec/`, `docs/decisions.md`, and
   `schemas/` / `conformance/` together.

Keep an issue's body updated as its living context (scope, current state, open questions, exit
criteria), and use comments for decisions, milestones, and review summaries rather than session
logs. Use checklists in the issue body for sub-tasks; open GitHub sub-issues only when work splits
into independent pull requests or parallel tracks, and use draft pull requests for in-progress code.

## Commits

### One logical change per commit, green on its own

Each commit builds and passes the applicable local checks in [`AGENTS.md`](AGENTS.md).
CI runs `python3 scripts/check.py` per commit on Linux for commits that have the check
entry point. It uses the historical checks for older commits, without imposing Cargo's
`--locked` retroactively (see [Pitfalls](docs/pitfalls.md)).
Pull requests are merged with their commits kept, so `git bisect` works on `main`.
Plan the commit sequence up front and commit each logical slice as soon as it is green;
do not accumulate a multi-layer feature into a single commit at the end. Keep spec/ADR
updates (`docs/spec/`, `docs/decisions.md`), atomic schema/type/conformance changes (with
the callers needed to compile), independent crate or runtime layers, CLI/MCP surfaces, and
end-to-end tests or `docs/STATUS.md` in separate commits whenever each can stand green on
its own. Split work across multiple pull requests when it spans independent subsystems.
Fold fix-ups into the commit they fix before review ends.

### Message

```
<type>(<scope>): <summary>

<body: why, not what>

Refs: #N
Signed-off-by: Full Name <email>
```

- **Language:** English.
- **Subject:** [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/), at most
  72 characters, imperative mood, no trailing period. `!` after the scope marks a breaking change
  to a schema, wire format or public API, explained in the body.
- **Types:** `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.
- **Scopes:** a crate's directory name under `crates/` (`kernel`, `host`, …), a component
  outside the workspace (`python-driver`, a tool's directory name) or an area (`spec`, `schema`,
  `conformance`, `deps`). Omit the scope only when a change has none of these.
- **Body:** why the change is needed and what it trades off. Wrap at 72 characters.

### Trailers

| Trailer | When | Enforced |
| --- | --- | --- |
| `Signed-off-by: Full Name <email>` | Every commit, matching the author. Certifies the [Developer Certificate of Origin](https://developercertificate.org/) | Yes |
| `Refs: #N` | Every commit that touches `schemas/`, `conformance/`, or `docs/spec/` (linking the GitHub Issue/PR; historical commits use `Refs: ADR-NNN`). The referenced issue/PR or historical ADR must exist (the script checks only that the ADR exists) | Yes |

The sign-off is the contributor's statement; only a person gives it. Enable it once per clone
with `git config core.hooksPath .githooks`: the `commit-msg` hook then adds your sign-off to
every commit.

Contributions are licensed under the [Apache License, Version 2.0](LICENSE), as its section 5
states; contributors keep the copyright to their contributions.

Commit with your GitHub noreply address (`<id>+<login>@users.noreply.github.com`, shown under
GitHub's e-mail settings), set with `git config user.email`. GitHub links a commit to whichever
account has verified its e-mail, so another address can credit another account, and every
commit, its sign-off included, publishes the address.

## ATA Rust Module & Test Standard

Layout rules for Rust crates under `crates/`. Sizes are soft guidance, not hard limits.

### Modules

- **No `mod.rs`.** A module with children is `gate.rs` plus a `gate/` folder holding `gate/part.rs`.
- **No single-file folders under `src/`.** Open a folder only for 2–3 or more real sibling parts.
- **Shallow trees.** At most one folder level below a crate's `src/` (`gate/attempt.rs`, or
  `builtin/command.rs` under `src/builtin.rs`); a module that would need a deeper folder stays one
  file.
- **Crate map.** Every `lib.rs` and `main.rs` starts with a 5–10 line `//!` crate map: what the
  crate is, then one line per module.
- **Module header.** Every other module starts with a one-sentence `//!` stating its single
  responsibility (1–2 lines).
- **Size.** One clear responsibility per file is the rule. A file beyond roughly 800–1000 lines is
  a split candidate; a file under roughly 150 lines may be a micro file that belongs in its owner.
  Check, do not mechanically split or merge.

### Tests

- **Private unit tests** (roughly under 250 lines) stay inline at the bottom of the file as
  `#[cfg(test)] mod tests { … }`. Never a separate `src/**/tests.rs`. A larger suite that uses
  only the public API goes to `tests/`.
- **`tests/conformance/main.rs`** (plus sibling files declared as `mod x;`): spec, schema and
  mathematical conformance against vectors.
- **`tests/contract/main.rs`** (plus siblings): the crate's behavior contract, with files mapping
  1:1 to `src/` modules. Shared helpers live in `main.rs` or a `support` sibling.
- **`e2e`**: end-to-end flows across crates, binaries, the CLI and MCP; one file per target
  (`tests/mcp.rs`), and a `tests/<target>/` folder only for a target with many scenario files
  (`tests/cli/`).

### Single entry

`cli` and `mcp` never copy business logic; they wrap `ata_runtime::Runtime` methods, so both
front ends behave identically.

## Pull requests

Fill in the template: what was verified and what was not. A spec or architecture change needs an
accepted `type:arch` issue (with [`docs/decisions.md`](docs/decisions.md) updated) before it is
merged, including approval of any revision it relies on.
