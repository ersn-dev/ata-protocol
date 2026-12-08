# ADR-028: Agent context envelope

- Status: Accepted
- Date: 2026-12-06

## Context

Agents and harnesses need the same migration context regardless of which harness runs them
(ADR-023, ADR-024). The envelope below was part of ADR-018 and is unchanged. Tool
contributions to it use the contribution shape in ADR-018.

## Decision

The workflow supplies a versioned `ata.agent-context/0` envelope, independent of agent or
harness. It includes `unit`, session `counterpart` identities, workflow `phase` and kernel
`status`. Ordered `items` have `id`, `source`, `severity` (`error`, `warning` or `info`),
`category` and `message`. They may carry a contract outcome, location, visible evidence
values (distinguishing baseline, expectation and port), or safe artifact references.
An observation location identifies the scenario and uses ADR-020's point-qualified path for
a value location. File locations and references are relative to the repository root.
`text` entries carry `source` and `body`; `data` is keyed by source namespace. Sources are
`ata` and `tool:<name>`; item categories are namespaced to their source.

Build the ATA portion from the kernel's read-only visible projection and the relevant target
workspace state after partitioning. Do not expose unreleased held-out inputs, observations
or references that resolve to them through context or other agent-facing results.

A tool `context` command receives the envelope as `context` (ADR-018). Tool contributions
are added to it; no contribution can replace or alter ATA's fields or items.

Identical logical inputs produce the same canonical envelope bytes across harnesses.
Harness identity, timestamps, process ids and invocation details are not inputs.

## Why

One harness-independent envelope gives every agent the same information and keeps held-out
evidence out of agent-facing results.

## Rejected alternatives

- Let a tool replace the envelope: the tool could hide kernel findings from the agent.

## Consequences

P2b (H10) verified byte-identical canonical `ata.agent-context/0` envelopes across Codex CLI,
Antigravity (`agy`), and `omp` without provider-specific branching.
