# ADR-005: The trace stores *what*, the IDL stores *how*

- Status: Accepted
- Date: 2026-12-04

## Decision

A trace records values in core types. Representation (integer width and sign, float precision, array length, pointer/length pairs) lives in the IDL.

## Why

Representation details must not leak into values, or traces stop being portable across targets.

## Rejected alternative

Embedding representation in the trace.
