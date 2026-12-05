# ADR-024: Kernel, Scenario Engine and Workflow

- Status: Accepted
- Date: 2026-12-05

## Context

Recording, replay, comparison, planning and orchestration were all candidates for the kernel.
Putting domain or execution knowledge there would require a kernel change for every new kind of
migration; keeping too little there leaves no verification authority.

## Decision

Three responsibilities. They are responsibilities, not a fixed set of physical modules: a part
may become an independent component when a concrete need appears (planning today is a step of
the workflow).

1. **Kernel: the verification authority.** Evaluates evidence, owns baselines, decisions,
   contracts (ADR-027), scenario selection and held-out partitioning (ADR-026), the gate and
   status. Internally modular; closed to plugins and agents, which cannot override its rules. It
   knows no domain (functions, HTTP, UI, chains) and no execution shape (batch, sequence,
   actors): it sees scenario ids, observation-point ids, observations as canonical values,
   evidence items and the identities of whoever produced them.
2. **Scenario Engine.** Recording and replay are the same engine run against two drivers: the
   original's and the port's. Execution shape lives in the engine-driver contract.
3. **Workflow.** Planning, the agent loop and migration phases, shipped as a default recipe that
   uses only public APIs and can be replaced.

Gate input is a list of **evidence items**: `{kind, claim, scenarios, verifier identity, bound
inputs, status}`. Differential comparison against a baseline is one kind. The kernel's own
checks (baseline reproduction, completeness, its built-in comparison) are never optional where
they apply; external verifiers add evidence and cannot clear a mismatch the kernel found.

"Immutable kernel" means plugins and agents cannot change the authority or its invariants, not
that the source never evolves. New verification semantics (a new evidence kind) arrive as
versioned standard changes with conformance fixtures. New domains and new execution shapes do
not touch the kernel.

## Why

The authority must be one closed place, or the verdict is negotiable. Everything that knows a
technology lives outside it, so the kernel stays stable as ATA grows to new kinds of migration.

## Rejected alternatives

- A kernel that knows execution shapes or domains: kernel change per new kind of migration.
- Fixed physical modules for execution and planning: abstraction without a current need.
- Accepting external verifier results only (an attestation hub): the kernel would hold no
  authority of its own.

## Consequences

- ADR-020, ADR-021 and ADR-022 gain evidence items, observation points and contract categories.
- Internal boundaries follow the block interface rules (owned data in and out, no shared state),
  so promoting a part to a public contract later is cheap; it is promoted only when a second
  implementation or an independent author appears.
