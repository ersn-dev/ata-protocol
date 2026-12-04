# ADR-022: One kernel API

- Status: Proposed
- Date: 2026-12-04

## Context

The orchestrator, CLI and MCP need the same migration operations. Implementing validation or
state transitions in each front end would make the invariants depend on the caller.

## Decision

The kernel exposes these operations. Except for initialization, each requires a session.
Operations naming a unit require a unit in the committed IDL. The kernel serializes its
operations against the repository store.

| Operation | Result |
| --- | --- |
| `init {source:{plugin,role},target:{plugin,role},out}` | Created session. |
| `discover` | Discovered and committed IDL. |
| `record {units?}` | Baselines committed in request order. Omission selects all discovered units. |
| `baseline {unit}` | Committed baseline trace, without invoking either role or writing evidence. |
| `scaffold {unit}` | Paths written by the target, relative to its workspace. |
| `verify {unit}` | Target revision and comparison report, without writing evidence. |
| `propose {unit,action,case_id?,reason}` | Logged proposal bound to the current baseline. |
| `proposal {proposal}` | Recorded proposal and its digest, without writing evidence. |
| `decide {proposal,proposal_digest,approve}` | Signed decision; restricted to the confirmed user channel. The digest must match the exact proposal shown to the user. |
| `gate {unit}` | Signed pass or fail with evidence and failure reasons (ADR-021). |
| `status {unit?}` | Computed progress and reasons, including unverifiable decisions. Omission selects all discovered units. |

Recording validates that the source returned exactly one trace per requested unit, in request
order, with each header's unit and revision matching the request and `source.revision`. It then
writes the traces and commits them in the audit log. Replacing a baseline requires an authentic
approval of a `re-record` proposal bound to that unit and existing trace digest. To propose an
`accept`, supply a case id with a current, unaccepted mismatch and an actual observation, as
established by a fresh verify; the kernel binds the proposal to that observation's digest.
MCP and the orchestrator must not expose or invoke `decide`.

Errors have a stable code and a human-readable explanation. Codes include `no_session`,
`already_initialized`, `unknown_unit`, `not_recorded`, `baseline_exists`, `no_mismatch`,
`role_failure`, `invalid_state_file`, `locked`, `invalid_request`, `unknown_proposal`,
`proposal_changed`, `already_decided`, and `storage_failure`. A gate for a known unit records a
signed failure when its evidence or checks fail; a failure to commit the gate itself is an
operation error.

## Why

A single surface ensures that untrusted proposals, stale evidence and commit points are treated
identically across clients while keeping roles and storage replaceable.

## Rejected alternatives

- Direct state writes from the clients: bypasses serialization and authorization.
- Implement gate as client-side steps: permits an attestation separated from its evidence.

## Consequences

Clients handle presentation, role wiring and user confirmation, not migration state logic.
Making the decide operation available to an agent violates the trust model.
