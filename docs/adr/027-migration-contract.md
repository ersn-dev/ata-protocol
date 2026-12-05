# ADR-027: Migration contract

- Status: Accepted
- Date: 2026-12-05

## Context

Not every migration preserves behavior: security fixes, bug fixes, modernized UI and deliberate
API changes are goals. Approving every expected difference case by case does not scale, and
loose rules would let an agent declare anything acceptable.

## Decision

A **migration contract** is one user-approved, signed, versioned document per scope. Five
categories, kept distinct in every evidence report:

| Category | Mechanism | Report status |
| --- | --- | --- |
| `preserve` (default) | Comparison against the baseline | `match` |
| `may-differ` | Path-scoped ignore rules (richer rules later) | `differs-as-allowed` |
| `out-of-scope` | Excluded paths or observations, listed separately | not counted as verified |
| `must-change` | User-authored expectation for a scenario that has a baseline | `meets-new-expectation` |
| `new-requirement` | User-authored expectation for a scenario without a baseline | `meets-requirement` |

- An expectation never replaces or deletes the baseline. Original observation, user expectation
  and port observation are kept as separate evidence sources. `must-change` passes only when the
  port meets the expectation; differing from the source is not enough. The kernel warns when an
  expectation equals the source baseline.
- Plugins may propose contract templates and agents may propose changes; only the user
  approves, through the decision channel. The gate binds the contract digest; changing it
  invalidates verdicts; loosening is shown as a diff and broad rules warn.
- No contract language beyond these mechanisms until a prototype needs one.

## Why

It lets ATA verify migrations that intentionally change behavior without inflating the claim of
what was verified.

## Rejected alternatives

- Case-by-case acceptance only: does not scale, hides intent.
- A general contract DSL: unneeded now and hard to keep trustworthy.

## Consequences

- Evidence reports always break a verdict down by category.
