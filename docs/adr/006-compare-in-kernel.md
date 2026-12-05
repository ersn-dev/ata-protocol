# ADR-006: Authoritative comparison in the kernel, execution outside it

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Decision

When recording or replay is applicable, it runs outside the kernel on either side
(ADR-024/026) and emits canonical observations. Conversion from native values is not
comparison. The kernel alone applies the authoritative comparison and its comparison-time
normalization. Diagnostic results and additional evidence do not replace it.

## Why

One authoritative comparison rule is consistent across technologies and execution shapes.

## Rejected alternative

Letting either side decide for itself whether observations match.
