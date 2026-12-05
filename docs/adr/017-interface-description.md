# ADR-017: Neutral interface description

- Status: Proposed; to be revised per ADR-026
- Date: 2026-12-04

## Context

A target role needs enough information to scaffold a unit and decode its recorded arguments.
The kernel must not depend on either language's syntax or type system.

## Decision

An IDL document is a UTF-8 JSON object with `schema` (`urn:ata-protocol:schema:idl:0`) and a
`units` array, possibly empty. Readers reject duplicate object members and accept the ADR-015
JSON nesting floor. Each unit has an opaque, unique string `id`, `kind` equal to `function`,
an ordered `params` array and a `returns` type. Each parameter has a string `name`, unique
within its unit, and a `type`. Parameters are positional; `params` is required even if empty.

A type is an object with a string `type` member:

| Type | Other members |
| --- | --- |
| `null`, `bool`, `string`, `bytes`, `unknown` | None |
| `int` | `bits`: integer from 1 to 4294967295 or `unbounded`; `signed`: boolean. Both required. |
| `float` | `bits`: 32 or 64, required. |
| `list` | `items`: a type, required; `len`: optional integer from 0 to 9007199254740991. |
| `map` | `key` and `value`: types, both required. |
| `x-` followed by a nonempty name | Defined by the extension. |

Any type may add `nullable: true`. False is expressed by omission. `unknown` is explicit;
a target must refuse to scaffold an interface it cannot represent, not guess a representation.

Units, parameters and types permit additional `x-` members with a nonempty name; extension
types may carry other members defined by that extension. Unspecified members are otherwise
invalid. Writers use RFC 8785, including extension data. The canonical JSON of a unit is
what the target receives. In addition to schema validation, readers enforce unique ids and
parameter names and refuse numbers in extension data that overflow binary64.

## Why

A small explicit vocabulary describes what a call takes and returns without treating any
language as the default. Width, signedness and fixed length preserve useful representation
constraints; the length bound is the exact safe-integer bound for common JSON readers.

## Rejected alternatives

- Source-language signatures: a target would need parsers and type knowledge for each source.
- Inferring signatures from recordings: examples do not describe unobserved inputs or outputs.

## Consequences

A source can report incomplete knowledge explicitly. A target may understand extensions but
cannot silently substitute semantics for types it does not understand.
