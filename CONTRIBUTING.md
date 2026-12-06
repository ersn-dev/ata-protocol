# Contributing

Read [`AGENTS.md`](AGENTS.md) first: it holds the checks, code rules and invariants. This file
holds the rules for commits and pull requests. `scripts/check-commits.sh <range>` enforces the
mechanical ones and CI runs it on every pull request.

## Commits

### One logical change per commit, green on its own

Each commit builds and passes the applicable local checks in [`AGENTS.md`](AGENTS.md).
CI runs `python3 scripts/check.py` per commit on Linux for commits that have the check
entry point. It uses the historical checks for older commits, without imposing Cargo's
`--locked` retroactively (see [Pitfalls](docs/pitfalls.md)).
Pull requests are merged with their commits kept, so `git bisect` works on `main`. Split
unrelated changes; fold fix-ups into the commit they fix before review ends.

### Message

```
<type>(<scope>): <summary>

<body: why, not what>

Refs: ADR-NNN
Signed-off-by: Full Name <email>
```

- **Language:** English.
- **Subject:** [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/), at most
  72 characters, imperative mood, no trailing period. `!` after the scope marks a breaking change
  to a schema, wire format or public API, explained in the body.
- **Types:** `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`.
- **Scopes:** a crate's directory name under `crates/` (`kernel`, `engine`, …), a component
  outside the workspace (`python-driver`, a tool's directory name) or an area (`spec`, `schema`,
  `conformance`, `adr`, `deps`). Omit the scope only when a change has none of these.
- **Body:** why the change is needed and what it trades off. Wrap at 72 characters.

### Trailers

| Trailer | When | Enforced |
| --- | --- | --- |
| `Signed-off-by: Full Name <email>` | Every commit, matching the author. Certifies the [Developer Certificate of Origin](https://developercertificate.org/) | Yes |
| `Refs: ADR-NNN` | Every commit that touches `schemas/` or `conformance/`. The ADR must exist at that commit: add it in the same or an earlier commit | Yes |

The sign-off is the contributor's statement; only a person gives it. Enable it once per clone
with `git config core.hooksPath .githooks`: the `commit-msg` hook then adds your sign-off to
every commit.

Commit with your GitHub noreply address (`<id>+<login>@users.noreply.github.com`, shown under
GitHub's e-mail settings), set with `git config user.email`. GitHub links a commit to whichever
account has verified its e-mail, so another address can credit another account, and every
commit, its sign-off included, publishes the address.

## Pull requests

Fill in the template: what was verified and what was not. A spec change needs an accepted
decision before it is merged, including approval of any revision it relies on.
