# ADR-021: Verification gate

- Status: Proposed
- Date: 2026-12-04

## Context

A successful replay is evidence about one build, not a durable claim about the source and port.
Only the kernel may make that claim (ADR-008).

## Decision

`gate(unit)` performs these steps under one kernel operation. Earlier failures prevent later
checks but still record the failed attempt for a known unit.

1. Load the committed baseline and check that `source.revision` equals its header revision.
2. Invoke `source.record` again. Its canonical trace must equal the committed baseline's
   canonical trace.
3. Call `target.prepare` to obtain revision R, then `target.run` at R on all baseline inputs.
   Require exactly one observation per case and no extras. Do not send expected results.
4. Compare by ADR-020. Every case must match or be covered by a current, authentic accept;
   stale accepts fail the gate. An unverifiable approval cannot cover a mismatch.
5. Call `target.check` at R. Require exactly the declared check ids, one result per id, all
   passing.
6. Check that both `source.revision` and `target.revision` remain unchanged.
7. Append a signed `gate` audit event. It holds `unit`, `at`, `passed`, `trace_hash`,
   `source_revision`, `target_revision`, `approvals_digest`, `counts` (`cases`, `matched`,
   `accepted`), and `reasons`. If a step failed, unavailable trace or revision fields are omitted
   and at least one reason is required. `approvals_digest` hashes the canonical sorted array of
   distinct proposal digests actually used (including `[]` when none were used). If several
   authentic accepts cover the same case and observation, use the first in proposal log order.
   Sign as in ADR-019. The audit append commits the result.

A unit is `verified` only if its latest authentic gate passed and its trace digest and source and
target revisions still agree with the current ones. Unauthenticated events cannot verify units.
Otherwise status is `recorded` if a committed baseline exists or `discovered` if not, with
reasons (for example, stale source, changed target, unverifiable gate, or failed checks).
`verify(unit)` runs the prepare, replay and comparison steps and returns the report; it does not
run the gate checks or write migration evidence.

## Why

A fresh source recording catches edited or non-reproducible baselines. Rechecking revisions
prevents publishing a pass for a different build or source. Deliberate differences remain
reviewable, scoped to exact observations, and do not count once stale.

## Rejected alternatives

- Cache a pass independently of its inputs: a later change could inherit an obsolete result.
- Compare stored observations without a replay: they need not describe today's target.

## Consequences

A gate builds and runs both sides as needed; it is intentionally stronger than a comparison.
A repository moved without its key cannot carry a verified status from signed foreign evidence.
