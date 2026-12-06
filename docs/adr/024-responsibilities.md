# ADR-024: Common migration infrastructure and closed verification kernel

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-05

## Context

Recording, replay, comparison, planning and orchestration were all candidates for the kernel.
Putting domain or execution knowledge there would require a kernel change for every new kind of
migration; keeping too little there leaves no verification authority.

## Decision

ATA has two responsibilities, not two prescribed modules:

1. **Common migration infrastructure.** Provide language- and domain-neutral capabilities
   such as recording, replay, scenario management, planning and orchestration. They work
   together in the shipped workflow, which uses public interfaces. A user can instead use
   individual capabilities through language-neutral interfaces in a workflow of their own.
   Recording and replay use the same Scenario Engine with the original and port drivers
   respectively. The engine–driver contract handles execution shape. Neither the engine
   nor the workflow is a separate architectural responsibility.
2. **Minimal, closed verification kernel.** Evaluate evidence and own migration state,
   baseline acceptance, contract revisions (ADR-027), enforcement of selection policy
   and held-out partitioning (ADR-026), the gate and status. The kernel records user
   decisions; it does not make them. It knows neither domains nor execution shapes, only
   scenario and observation-point IDs, canonical observations and bound evidence.

Gate input consists of evidence items, each with a kind, claim, scenario scope, verifier
identity, bound inputs and status (wire details in proposed ADR-029). Baseline reproduction,
completeness and built-in comparison are mandatory where applicable. External checks add
evidence; they cannot overrule a kernel mismatch. Replacing the workflow or execution
capability does not replace user approval or any applicable kernel check.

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

- Use owned data and no shared state at internal boundaries. Reuse does not require making
  every internal interface a standard: promote a boundary when a second implementation
  or an independent author needs it. Do not prescribe physical modules or categories.
