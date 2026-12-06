# ADR-015: Canonical value encoding in JSON

- Status: Accepted; revision proposed
- Revised: 2026-12-06 (vision alignment)
- Proposed revision: 2026-12-06 (canonical identity); awaiting approval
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
   `[a-z0-9][a-z0-9._/-]*`; their payload is opaque JSON within the limits of item 10, compared
   byte for byte in canonical form unless a later decision supplies a comparator. Further
   official tags (`$decimal`, `$id`, `$ref`, `$opaque`, …) are added by their own ADRs; until
   then they are invalid.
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
   bytes. A `native` note is part of that text: a noted value has a different canonical text
   and digest from the same value without a note, although comparison ignores notes
   (ADR-020). Strings and member names are never Unicode-normalized.
8. **Readers accept JSON nested at least 1024 levels deep** (arrays and objects, counted in the
   text): real recordings reach a few hundred levels (formatter document trees), and a floor lets
   any writer rely on any reader up to it. Readers may accept more and refuse deeper input with
   an error rather than a crash; a later ADR may raise the floor.
9. **Identity uses canonical text.** A value position is a member an ADR declares to hold an
   ADR-015 value: a step `input`, every observation component except `result`, and
   `result.ok`, wherever such records appear (pools, baselines, contract expectations,
   reports). Map keys, list items and extension payloads are inside that value. Wherever an
   ADR hashes, signs or stores a JSON document, decode its values and re-emit the document
   with every value in canonical form, the whole document serialized per RFC 8785; members
   outside value positions, including envelope fields and `x-` metadata, are kept. Store that
   text, hash it, and send its values unchanged in every request the kernel builds. Do not
   reject a valid value only because it is not canonical. A stored object (ADR-019) must
   equal its canonical text. A selector is a string, not a value; ADR-020 requires its map
   keys in canonical form.
10. **Plain JSON stays portable.** In every JSON document an ATA ADR defines, every number
   outside value positions or inside an extension payload has magnitude at most 2^53 − 1
   after rounding to the nearest binary64 (ties to even). A member an ADR types as an integer
   is judged by its binary64 value, so `0.0` and `0` are the same member value. Every string
   and member name is a sequence of Unicode scalar values. These rules constrain spelling,
   not what can be recorded: core values keep integers of any size (`$int`), every binary64
   (`$float`) and every string, and an extension writes larger numbers, exact decimals or
   non-scalar code units in its payload as strings or arrays of safe integers.

JSON Schema cannot see lexical form (`3` and `3.0` are the same number to it) or compare map
keys. `schemas/value.schema.json` checks the shape; a conforming reader also enforces the lexical
and key rules above. `conformance/value/cases.json` holds the cases a reader must pass. Each case
holds its input as JSON *text*, since parsing it would erase the lexical differences under test;
`rejected_by` says whether the schema alone rejects an invalid input (`schema`) or only a
conforming reader does (`reader`); a `reader` case is valid against the schema when format
annotations are not asserted.

## Why

Every alternative that keeps a short form for floats or maps fails the test above in at least
one mainstream parser. Tag names equal to type names leave one list to learn. A single canonical
text makes recordings diffable in review and hashable for tamper checks. Hashing the canonical
re-emission rather than the submitted bytes gives equal documents one digest however they were
spelled. The number limit of item 10 is the range every mainstream parser reads identically,
so every implementation writes the same canonical text and digest.

## Rejected alternatives

- Plain JSON numbers for floats: `3.0` and `3` are indistinguishable to JavaScript.
- `$num` / `$bigint` (the founding draft, after rust-anything's JavaScript codec): a second set of
  names beside the type names, and floats still ambiguous.
- Plain objects for string-keyed maps: plain objects then cannot be tags without escaping, and
  maps would have two encodings.
- Escaping marker-shaped user objects (rust-anything's `$object`): needed only because plain
  objects carry data.
- Rejecting non-canonical values at hashing boundaries: contradicts item 7, and equal documents
  would still be refused for their spelling.
- Limiting only integer tokens outside values: `-9.007199254740992e15` would be admitted and
  then written canonically as an unsafe integer token, so canonical text would not re-read.

## Consequences

- Float-heavy traces are larger: each float carries `{"$float": …}`.
- Native-to-canonical conversion is needed wherever values are captured. Reuse an existing
  conversion when it covers the native types; the encoding does not require a custom codec.
- Canonical writers must implement RFC 8785 number formatting; most languages have a library.
- The optional comparator mentioned above remains open. ADR-020 specifies canonical payload
  equality without custom comparators; P2a/H12 showed that encoding alone cannot express a
  tolerance, so tolerant comparison needs a later decision.
