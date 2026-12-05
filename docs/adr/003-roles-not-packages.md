# ADR-003: Roles are separate; packaging is free

- Status: Superseded by ADR-025
- Date: 2026-12-04

## Decision

The standard defines roles (source, target, bridge capability). A package may contain several roles. The kernel talks to roles only.

## Why

Keeps the N+M structure while letting rust-anything stay one package (11 source roles, 1 Rust target role).

## Rejected alternative

Each package being a closed language pair (N×M).
