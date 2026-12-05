# ADR-004: Eight core types plus tagged extensions

- Status: Accepted
- Date: 2026-12-04

## Decision

Values are `null`, `bool`, `int`, `float`, `string`, `bytes`, `list`, `map`. Tools can encode
other native types as `$x-<name>` values; the kernel preserves valid extension tags and
payloads without knowing their native meaning. ADR-015 defines their encoding and validity
rules, including the optional `native` note.

## Why

Few types, but lossless: merging int and float would hide the difference between `3` and `3.0`.

## Rejected alternative

Lossy simplifications such as a single "number" type.
