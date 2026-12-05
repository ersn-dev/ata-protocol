# ADR-005: Observations store what happened, not native representation

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Decision

Observations record values in the canonical model (ADR-004/015). Representation constraints
(integer width and sign, float precision, array length, pointer/length pairs) stay with the
tool. A tool may describe them in an IDL; they do not require one (ADR-026, proposed ADR-017).

## Why

Keeping representation details out of observations makes the evidence portable across targets.

## Rejected alternative

Embedding representation constraints in observations.
