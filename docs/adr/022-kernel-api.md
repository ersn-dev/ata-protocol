# ADR-022: One kernel API

- Status: Proposed; to be revised per ADR-024
- Date: 2026-12-04

## Context

The orchestrator, CLI and MCP need the same migration operations. Implementing validation or
state transitions in each front end would make the invariants depend on the caller. A second
implementation needs exact shapes, transitions and error rules.

## Decision

`schemas/api.schema.json` (`urn:ata-protocol:schema:api:0`) defines, for each operation, the
request, the response and the error object `{code, message}`. Every operation takes the
repository lock for its whole duration. Every operation except `init` requires a session.

| Operation | Request | Writes | Result |
| --- | --- | --- | --- |
| `init` | `{source, target, out}` | session, key | session |
| `discover` | `{}` | object + `discover` | IDL |
| `record` | `{units?}` | objects + one `record` | `{unit, trace_hash}` per unit, in request order |
| `baseline` | `{unit}` | nothing | authenticated baseline trace text |
| `scaffold` | `{unit}` | target workspace only | paths relative to `out` |
| `verify` | `{unit}` | nothing | target revision, report, `baseline_authenticated` |
| `propose` | `{unit, action, case_id?, reason}` | `propose` | proposal |
| `proposal` | `{proposal}` | nothing | proposal and its digest |
| `decide` | `{proposal, proposal_digest, approve}` | `approve`/`reject` | decision |
| `gate` | `{unit}` | `recover`? + `gate` | gate event (ADR-021) |
| `status` | `{unit?}` | nothing | per unit: status, reasons, unverifiable decisions |

Transitions per unit: absent → `discovered` (in the committed IDL) → `recorded` (a `record` line
names it) → `verified` (computed, ADR-021). A new `record` or any change to the context,
revisions or approvals returns it to `recorded`. Rediscovery may drop a unit; its evidence stays
in the log.

Rules:

- `record`: an empty selection, or an omitted selection on an empty IDL, is a no-op with an
  empty result and no log line. A unit named twice is `invalid_request`. The source must
  return one trace per requested unit, in order. Each trace must:
  - be valid;
  - carry the requested unit, the current `source.revision` and the source role's `lang`;
  - give every case as many arguments as the unit has parameters (otherwise `role_failure`);
  - observe only what the target role supports (otherwise `unsupported_observation`).

  Replacing an authenticated baseline needs an unused approved `re-record` for that baseline
  (otherwise `baseline_exists`).
- `propose`: `case_id` is required for `accept` and forbidden for `re-record`. The baseline must
  be authenticated. An `accept` runs a fresh verify; the case must be a current, unaccepted
  mismatch with an actual observation (otherwise `no_mismatch`). The kernel binds the proposal to
  that observation's digest.
- `decide`: user channel only, after interactive confirmation of the exact proposal returned by
  `proposal`. MCP and the orchestrator must not expose or invoke it.
- Role errors are reported as `role_failure` (or, in a gate, as a signed failure reason). They are
  never mismatches. A gate for a known unit always appends a signed outcome; failing to append
  it is an operation error.

Error codes: `no_session`, `already_initialized`, `unknown_unit`, `not_recorded`,
`baseline_exists`, `no_mismatch`, `role_failure`, `unsupported_observation`,
`invalid_state_file`, `unverifiable_history`, `locked`, `invalid_request`, `unknown_proposal`,
`proposal_changed`, `already_decided`, `storage_failure`. When several apply, the first in this
order wins:

1. `locked`
2. `no_session` / `already_initialized`
3. `invalid_state_file`
4. `invalid_request`
5. `unknown_unit` / `unknown_proposal`
6. `not_recorded`
7. `proposal_changed`
8. `unverifiable_history`
9. `already_decided` / `baseline_exists`
10. `role_failure` / `unsupported_observation` / `no_mismatch`
11. `storage_failure`

## Why

A single surface with a published schema keeps untrusted proposals, stale evidence and commit
points identical across clients and implementations, while roles and storage stay replaceable.

## Rejected alternatives

- Direct state writes from the clients: bypasses serialization and authorization.
- Gate as client-side steps: permits an attestation separated from its evidence.

## Consequences

Clients handle presentation, role wiring, `out` containment and user confirmation, not
migration state logic. Making `decide` available to an agent breaks the trust model.
