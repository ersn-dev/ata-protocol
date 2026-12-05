# ADR-016: Trace format

- Status: Proposed; to be revised per ADR-026
- Date: 2026-12-04

## Context

The kernel needs a recording it can replay and compare without knowing either language. A
call must be independently replayable, and an approval must identify exactly what was recorded
and observed.

## Decision

A trace records one unit. It is UTF-8 JSON Lines: one header, then at least one case, each
terminated by LF, including the last line. Blank lines are invalid. Readers reject duplicate
object members. Every embedded ADR-015 value is accepted to its own JSON nesting floor;
the enclosing trace objects and arrays add their own levels on top of that floor.

The header contains `schema` (`urn:ata-protocol:schema:trace:0`), `unit` (the IDL id), `source`
(`lang` and `revision`, both strings), `compare` (`key_order` and `messages`, both booleans),
and `observes` (an array of distinct names, possibly empty). `source.revision` is the source
role's opaque revision of the unit, its dependencies and recording configuration; it equals
the revision returned by `source.revision` for that unit. Observation names are `args_after`,
`stdout`, or `x-` followed by a name matching `[a-z0-9][a-z0-9._/-]*`. Trace and plugin
schemas use this same name definition. A trace can be recorded for a session only if its
target role declares support for every name in `observes` (ADR-018).

A case contains an `args` array of positional ADR-015 values and a `result` with exactly one
of `ok` (an ADR-015 value) or `error`. An error contains a string `kind` (`error` or an `x-`
name), and may contain string `message` and `native` members. An absent message is distinct
from an empty message. The case also contains `after` with an `args` array iff `args_after`
is observed, and `channels` with a `stdout` bytes value iff `stdout` is observed. The two
argument arrays must have the same length. Empty bytes are valid. Keyword arguments and
sequences of steps are not supported.

At every trace object outside ADR-015 values, additional members are allowed only with `x-`
followed by a nonempty name. These members are opaque metadata, retained at their original
locations in canonical traces but ignored for replay and comparison. Extension observation
names in the header impose no stage-1 case fields.

The observation of a case is the object containing its `result`, optional `after`, and optional
`channels`. Canonical output uses RFC 8785 for each object, with ADR-015 canonical forms for
values. All digests are `sha256:` followed by the lowercase hexadecimal SHA-256 of the UTF-8
bytes:

- `case_id`: just the canonical object containing `args`. Duplicate case ids are invalid.
- `observation_digest`: just the canonical observation, without `x-` metadata in its envelope.
- `trace_hash`: the canonical header and case lines, including `x-` metadata, in recorded order,
  each followed by LF.

The line schema accepts either the header or a case. A conforming reader also checks framing,
line order, case identity, observation consistency and ADR-015 rules the schema cannot express.

## Why

JSON Lines keeps recordings diffable and lets a reader process one call at a time. Positional
arguments and independent cases are enough to start replaying functions. Canonical bytes make
formatting immaterial to trace identity and bind approvals to specific observations.

## Rejected alternatives

- One JSON array of cases: less convenient to review and process as a stream.
- Sequence-dependent scenarios: the kernel would need to model state or replay prefixes.
- Hashing the input bytes: changing indentation or a valid value spelling would invalidate approvals.

## Consequences

Source roles must record deterministic, independent calls. A later ADR can add more capabilities
without requiring a new value encoding or a different recording format.
