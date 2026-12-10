# Security Policy

ATA decides whether a migration is `verified`. A way to reach that verdict without the evidence
the gate requires is a security issue, even when no secret or system is exposed.

## Reporting a vulnerability

Report privately through GitHub: **Security → Report a vulnerability** on this repository.
Do not open a public issue, pull request, or discussion for a suspected vulnerability.

Include the affected commit, the steps or a minimal tool/fixture that reproduces it, and what an
attacker controls (agent channel, tool manifest, repository files, local user). This is a
volunteer project: reports are handled on a best-effort basis, and fixes are disclosed in a GitHub
security advisory once released.

## Supported versions

ATA has no releases yet. Only the latest commit on `main` is supported.

## In scope

- Reaching user-only operations (`decide`, `init`, `recover`) from the agent channel or MCP.
- Producing a passing gate without the bound evidence: forged or replayed approvals, stale
  baselines, contracts or policies, or evidence that does not match its bindings.
- Revealing withheld held-out scenarios or results through agent-facing views, logs, or files.
- Satisfying a configured verifier check without running the pinned verifier.
- Bypassing state authentication, enrollment pinning, or the local authority directory.

## Out of scope

Documented limitations in [STATUS.md](docs/STATUS.md), notably: the runtime is not a sandbox,
and a tool that can read the baseline can fabricate matching observations. Tools, drivers, and
engines run with the user's privileges by design.
