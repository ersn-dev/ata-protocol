# ADR-004: Eight core types plus tagged extensions

- Status: Accepted
- Date: 2026-12-04

## Decision

Values are `null`, `bool`, `int`, `float`, `string`, `bytes`, `list`, `map`. Anything else is a `$`-tagged extension; plugin types live under `$x-<name>`. The kernel carries unknown tags through unchanged.

## Why

Few types, but lossless: merging int and float would hide the difference between `3` and `3.0`.

## Rejected alternative

Lossy simplifications such as a single "number" type.
