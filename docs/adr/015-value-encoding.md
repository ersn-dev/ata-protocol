# ADR-015: Canonical value encoding in JSON

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-04

## Context

ADR-004 fixes eight core types. Recordings travel as JSON, and each implementation reads
them with its own language's JSON parser. Parsers disagree where JSON is ambiguous: JavaScript
and Go's `interface{}` read every number as a binary64, so `9007199254740993` silently becomes
`9007199254740992` and `3` and `3.0` become the same value; JavaScript writes `-0` as `0`;
Python reads `-0` as an integer; JSON has no `NaN` or infinities; object keys can only be
strings. An encoding that relies on any of these loses exactly the differences ADR-004 exists to
keep.

## Decision

The test: a value written by one implementation is read back without loss by the standard JSON
parser of any mainstream language, with no knowledge of the writer.

1. **A plain JSON object is never data.** It is a *tagged value*: exactly one member whose name
   starts with `$` (the tag), plus an optional `native` member holding a string note.
   Any other shape is invalid.
2. **Tags are named after the type they encode.** Core tags: `$null`, `$bool`, `$int`, `$float`,
   `$string`, `$bytes`, `$list`, `$map`. Extension tags match `$x-<name>`, where `<name>` matches
   `[a-z0-9][a-z0-9._/-]*`; their payload is any JSON value, compared byte for byte in canonical
   form unless a plugin supplies a comparator. Further official tags (`$decimal`, `$id`, `$ref`,
   `$opaque`, …) are added by their own ADRs; until then they are invalid.
3. **Encodings:**

   | Type | Short form | Tagged form |
   | --- | --- | --- |
   | `null` | `null` | `{"$null": null}` |
   | `bool` | `true`, `false` | `{"$bool": true}` |
   | `int` | a JSON integer token with \|n\| ≤ 2^53 − 1: no fraction, no exponent, not `-0` | `{"$int": "<decimal>"}`, matching `0\|-?[1-9][0-9]*` |
   | `float` | none | `{"$float": <number>}` for finite values (never a negative zero; the number must be finite as binary64), or `{"$float": "NaN" \| "inf" \| "-inf" \| "-0"}` |
   | `string` | a JSON string | `{"$string": "…"}` |
   | `bytes` | none | `{"$bytes": "<base64>"}`, RFC 4648 §4 alphabet, padded, zero trailing bits |
   | `list` | a JSON array | `{"$list": […]}` |
   | `map` | none | `{"$map": [[key, value], …]}`, keys any value, no two keys equal |

4. **`float` is IEEE 754 binary64.** Narrower formats are native representation details
   (ADR-005), not different canonical types. All NaNs are one value; payload bits are not kept.
5. **`string` is a sequence of Unicode scalar values.** A source value that is not (an unpaired
   UTF-16 surrogate in JavaScript, Python's surrogate escapes) is not a `string`: record it
   as an extension value.
6. **Map entries keep the order the source observed.** Whether that order is significant is a
   comparison setting, not part of the value.
7. **Readers accept both forms; writers emit the canonical form.** Canonical form: the short
   form wherever one exists and no `native` note is present, serialized per RFC 8785 (JSON
   Canonicalization Scheme): no whitespace, members sorted by UTF-16 code units, ECMAScript
   number formatting. Every value has exactly one canonical text, so fixtures and hashes compare
   bytes.
8. **Readers accept JSON nested at least 1024 levels deep** (arrays and objects, counted in the
   text): real recordings reach a few hundred levels (formatter document trees), and a floor lets
   any writer rely on any reader up to it. Readers may accept more and refuse deeper input with
   an error rather than a crash; a later ADR may raise the floor.

JSON Schema cannot see lexical form (`3` and `3.0` are the same number to it) or compare map
keys. `schemas/value.schema.json` checks the shape; a conforming reader also enforces the lexical
and key rules above. `conformance/value/cases.json` holds the cases a reader must pass. Each case
holds its input as JSON *text*, since parsing it would erase the lexical differences under test;
`rejected_by` says whether the schema alone rejects an invalid input (`schema`) or only a
conforming reader does (`reader`).

## Why

Every alternative that keeps a short form for floats or maps fails the test above in at least
one mainstream parser. Tag names equal to type names leave one list to learn. A single canonical
text makes recordings diffable in review and hashable for tamper checks.

## Rejected alternatives

- Plain JSON numbers for floats: `3.0` and `3` are indistinguishable to JavaScript.
- `$num` / `$bigint` (the founding draft, after rust-anything's JavaScript codec): a second set of
  names beside the type names, and floats still ambiguous.
- Plain objects for string-keyed maps: plain objects then cannot be tags without escaping, and
  maps would have two encodings.
- Escaping marker-shaped user objects (rust-anything's `$object`): needed only because plain
  objects carry data.

## Consequences

- Float-heavy traces are larger: each float carries `{"$float": …}`.
- Native-to-canonical conversion is needed wherever values are captured. Reuse an existing
  conversion when it covers the native types; the encoding does not require a custom codec.
- Canonical writers must implement RFC 8785 number formatting; most languages have a library.
- The optional comparator mentioned above is an open compatibility question for the proposed
  gate: ADR-020 specifies canonical payload equality without custom comparators in that gate.
  P2/H12 informs whether any further comparison mechanism is warranted.
