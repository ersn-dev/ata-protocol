# ADR-016: Scenarios, observations and pool provenance

- Status: Proposed
- Date: 2026-12-05

## Context

Tools, users, generators and archives can all contribute scenarios (ADR-026). The same
scenario may describe one call or a stateful interaction. The engine and drivers need
instructions to execute it; the kernel needs stable identities and observation declarations
to check the evidence without knowing the language, domain or execution shape.

## Decision

Scenarios, pool entries and point observations are UTF-8 JSON objects with `schema` set to
`urn:ata-protocol:schema:scenario:0`. This format does not prescribe transport or file framing.

| Record | Members |
| --- | --- |
| Scenario | `schema`, `scenario_id`, `body`. |
| Body | `steps`, a nonempty ordered array of steps; `points`, a nonempty map keyed by point name. |
| Step | `action`, an opaque name, and optional `input`, one ADR-015 value. An omitted input is distinct from a present null value. |
| Point declaration | `after_step`, a zero-based JSON safe integer index into `steps`; `components`, a nonempty ordered array of distinct component names. More than one point may name the same step. |
| Point observation | `schema`, `scenario_id`, `point`, `observation`. `point` names one declaration; `observation` maps its component names to their captured values. |
| Pool entry | A scenario with a nonempty `provenance` array. Each record has `producer: {name, version, digest}` and `seed`. |

Names (actions, points, components and producers) match `[a-z0-9][a-z0-9._-]*` over the
whole string. Standard component names are `result`, `args_after` and `stdout`; other
components use `x-` followed by that same pattern. Objects with fixed fields reject
unlisted fields except `x-` members, which carry metadata, not program data, and do not
affect comparison. Entries in the point and observation maps are declarations and
components, not metadata. ADR-015 defines its own value tags.

All components carry ADR-015 values except `result`, which has exactly one of `ok` (an
ADR-015 value) or `error`. An error has `kind` (`error` or an extension name) and may have
string `message` and `native` fields; absent is distinct from empty. `args_after` records
post-step arguments and `stdout` records program output, not driver transport. An empty
capture is a value; a missing capture is not. A program error can be observed; a failure
of the driver, codec or infrastructure is not a program result.

Digests are `sha256:` plus the lowercase hexadecimal SHA-256 of the bytes. For JSON, use
RFC 8785 canonical UTF-8 with ADR-015 canonical forms for embedded values; for files, hash
their bytes. `scenario_id` hashes only `body`, including its extensions, preserving array
and ADR-015 map entry order. The schema, provenance, observations, partition and target are
not part of that identity. The address of a stored scenario or pool entry hashes the entire
record (ADR-019), not just its body. Merge contributions with the same scenario ID without
discarding origin records; archive links may be attached to provenance without changing
the scenario ID.

The producer's `version` is an opaque nonempty string. A manifest component uses its
component identity from ADR-018. For a non-component contribution, identify the origin by
name and source or submission revision, and digest the source artifact: hash the original
file bytes for an archive or input file, or the canonical submitted body for an inline
submission. No executable or manifest entry is required. `seed` is a nonnegative JSON safe
integer (at most 2^53 − 1), or `null` when unseeded or unknown. Provenance is neither
execution proof nor a partition assignment; only the kernel partitions the pool
(ADR-026, ADR-021).

Readers reject duplicate JSON object members, enforce ADR-015 lexical and map-key rules
and honor its nesting floor within embedded values, in addition to validating shape and
recomputing the body digest. The engine checks `after_step` is in range and captures each
declared point after its step and before the next. Only post-step anchors are defined.
Actions, input interpretation, translation and scheduling belong to the engine and drivers
(ADR-018, ADR-024, ADR-026). Replay supplies only the selected IDs and bodies, not
provenance, baseline values, expectations, comparison policy or partition labels.

For each applicable original or port capture stream, the kernel requires exactly one
usable record per expected `(scenario_id, point)` and exactly the declared components.
Missing, repeated, malformed or unexpected capture records fail completeness. The kernel
uses point names and component declarations, not step indexes or record arrival order,
to pair records. User expectations are validated against their selectors under ADR-020,
not as capture streams. Contract selectors and comparison reports share ADR-020's
whole-string `<point>:<path>` syntax, for example `after-call:$.result.ok{"key"}`.
Original observations, port observations and user expectations remain distinct
(ADR-027). ADR-019 defines baseline and gate bindings.

## Why

Content identity lets producers share inputs without claiming the same origin. Point names
let a one-step scenario and a multi-step scenario use the same verification rules. ADR-015
values and tool-scoped codecs let new native types cross the boundary without a new kernel
type or execution rule.

## Rejected alternatives

- One trace row per function call: fixes the execution shape and cannot express intermediate evidence.
- Key observations by arrival order or step number: couples verification to scheduling and cannot distinguish points at the same step.
- Put expected results or producer partition labels in the input: exposes comparison data
  or lets producers choose the partition.

## Consequences

- A scenario does not require an IDL. Tools can add action semantics, capture components
  and native codecs in their own scope without changing ATA.
- An observed baseline can link existing captures to declared points without claiming
  original-side replay. No special execution mode or pre-step or zero-step anchor is
  introduced for passive capture.
