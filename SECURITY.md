# Security Policy

ATA decides whether a migration is `verified`. A way to reach that verdict without the evidence
the gate requires is a security issue, even when no secret or system is exposed.

## Reporting a vulnerability

Report privately through GitHub: **Security → Report a vulnerability** on this repository.
Do not open a public issue, pull request, or discussion for a suspected vulnerability.

Include the affected commit, the steps or a minimal manifest/fixture that reproduces it, and what an
attacker controls (agent channel, manifest, repository files, local user). This is a
volunteer project: reports are handled on a best-effort basis, and fixes are disclosed in a GitHub
security advisory once released.

## Supported versions

ATA has no releases yet. Only the latest commit on `main` is supported.

## In scope

- Reaching user-only operations (`decide` including `--mode`, `recover`, `snapshot`, `--show-hidden`, or proposing a gate policy) from the agent channel or MCP.
- Producing a passing gate without the bound evidence: forged or replayed approvals, stale
  baselines, contracts or policies, or evidence that does not match its bindings.
- Revealing hidden scenarios or results through agent-facing views, logs, or files.
- Satisfying a configured checker check without running the pinned checker.
- Bypassing state authentication, enrollment pinning, or the local authority directory.

## Out of scope

Documented limitations in [STATUS.md](docs/STATUS.md), notably: the runtime is not a sandbox,
and a manifest command, driver, or target program that can read the baseline can fabricate matching observations. Operations, drivers,
checkers, and generators run with the user's privileges by design.
