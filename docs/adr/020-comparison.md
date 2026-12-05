# ADR-020: Compare baseline and replay observations

- Status: Proposed; to be revised per ADR-024
- Date: 2026-12-04

## Context

A target replays a baseline trace without seeing the recorded results (ADR-006, ADR-016,
ADR-018). The kernel needs a language-neutral rule for comparing the observations and a report
that identifies differences for review.

## Decision

1. **Pair observations by case id.** Compare the first observation for each recorded case.
   An absent observation is a mismatch at `$`. Report every unknown or repeated observation id,
   in runner order, as unexpected. Any unexpected entry prevents a gate pass, regardless of the
   status of the recorded cases.
2. **Compare values by their ADR-015 types**, without coercion. Ignore `native` notes at every
   depth, including in map keys. Booleans, integers and strings compare exactly; bytes compare
   bytewise. Binary64 floats compare by value, except that all NaNs compare equal and negative
   zero differs from positive zero. Lists compare by length and position. Values with the same
   extension tag compare solely by their RFC 8785 canonical payloads; custom comparators are
   deferred. A JSON member named `native` inside a payload is data, not a note. This amends
   ADR-015: readers must reject a payload containing a number whose canonical numeric value is
   an integer outside ±(2^53 − 1), regardless of decimal or exponent spelling or nesting.
   Larger integers in opaque payloads must be written as strings.
3. **Identify map keys by their canonical value text with all `native` notes removed.** With
   `key_order` false, compare by key; with `key_order` true, compare the entry sequence too.
   Distinct keys that differ only in their notes can share a comparison identity; pair those
   occurrences in entry order. Unpaired entries are missing or extra.
4. **Compare a return with a return and an error with an error.** Error kinds must match. Compare
   error messages only with `messages` true; an absent message differs from the empty string.
   Ignore error `native` notes. Compare post-call arguments and channels only when the header
   observes them.
5. **Report cases in trace order** as `match` or `mismatch`. A differing observation is
   `accepted` only if a signature-valid approved accept covers this unit, the current trace
   hash, this case id and the actual observation's digest (ADR-016, ADR-019). The digest is of
   the original observation, not the comparison with notes ignored. An absent observation
   cannot be accepted. Report each matching case with an approved accept for the current
   baseline as stale once, in trace order, even if its observation digest has changed. Stale
   accepts are informational: they do not change a case's status or block the gate.
6. **Report differences** as `path`, `kind` and optional `expected` and `actual` canonical JSON
   texts. The kinds are `type`, `value`, `missing`, `extra`, `length`, `error_kind` and
   `message`. Report result differences first, then the observed components in header order.
   A list length difference reports the two lengths, then comparison continues over the
   shared positions. If paired map entries have different relative order and `key_order` is
   true, first report a `value` difference at the map itself. Compare entries in recorded
   order, then report extra entries in runner order. A return versus an error reports
   `error_kind` at `$.result`; two different error kinds report it at `$.result.error.kind`.
   Report a message difference at `$.result.error.message`. Value details omit native notes.
   Paths include `$.result.ok[2]`, `$.after.args[0]` and `$.channels.stdout`; a map entry
   appends `{` + its canonical key text + `}`, as in
   `$.result.ok{"k"}`. An accepted case still reports its differences.

`conformance/compare/cases.json` specifies traces, replay observations, accepts and reports that
implementations must agree on.

## Why

A fixed equality rule gives the same answer for every language pair. Explicit trace settings
retain order and error text when they are part of the behavior. Digest-bound accepts do not
silently approve a new observation.

## Rejected alternatives

- Coerce values or use approximate float equality: that could hide a change in behavior without
  a decision from the user.
- Compare serialized observations directly: that would mistake representation notes and
  unobserved ordering or messages for behavior.
- Accept a case id without an observation digest: that would approve future differences never
  reviewed by the user.

## Consequences

- Plugins report observations; the kernel alone decides equality and applies approved accepts.
- Changing any compared behavior is a mismatch unless explicitly accepted. Unexpected
  observations block the gate; stale accepts do not (ADR-021).
