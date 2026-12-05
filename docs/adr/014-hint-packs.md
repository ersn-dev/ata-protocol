# ADR-014: Pair-specific knowledge lives in optional hint packs

- Status: Superseded by ADR-025
- Date: 2026-12-04

## Decision

Knowledge tied to a language pair ("Python `//` is `Math.floorDiv` in Java") ships in hint packs added to the agent's context.

## Why

Correctness always comes from recording + runner + comparison; hint packs only add speed, so N+M holds.

## Rejected alternative

Plugins knowing each other.
