# ADR-017: Optional neutral interface description

- Status: Proposed
- Date: 2026-12-05

## Context

An explicit signature is useful for generating bindings, scaffolding and choosing inputs.
Not every migration has a function signature. A scenario supplies inputs and declares what
to observe, independently of how either side represents or executes it (ADR-016, ADR-026).

## Decision

An interface description (IDL) is an optional tool artifact, not a prerequisite for
discovery, preparation, recording, replay or verification. Discovery returns opaque unit
identifiers (ADR-018), not signatures. The kernel neither receives IDL as a verification
input nor infers or materializes an IDL from scenarios. Observations and the approved
migration contract, not an IDL, define what the gate checks.

A tool may generate an IDL from source declarations or supply one explicitly, and use it
in its own operations or components: for example, `prepare` can choose a target
representation and generate a binding, and a scenario generator can choose inputs from
declared widths. The tool resolves the relevant interface by its opaque `id` and supplies
the artifact to the component that uses it. If that component cannot represent a required
type, including an unresolved `unknown`, it refuses the requested work explicitly rather
than guessing. A tool that does not use an IDL can work directly from native interfaces or
driver configuration. Bind IDL files used by the tool under ADR-018's ordinary artifact
rules; there is no special IDL exchange for drivers or the gate.

Tools that exchange neutral function descriptions can use the following format or agree
on a representation in their own scope. The standard IDL is a UTF-8 JSON object with
`schema` (`urn:ata-protocol:schema:idl:0`) and `units`, an array that may be empty. Each
unit has an opaque, unique string `id`, `kind` equal to `function`, `params` (an ordered,
possibly empty array) and `returns` (a type). Each positional parameter has a string
`name`, unique within the unit, and a `type`.

A type is an object with a string `type` member:

| Type | Other members |
| --- | --- |
| `null`, `bool`, `string`, `bytes`, `unknown` | None |
| `int` | `bits`: integer from 1 to 4294967295 or `unbounded`; `signed`: boolean. Both required. |
| `float` | `bits`: 32 or 64, required. |
| `list` | `items`: a type, required; `len`: optional nonnegative JSON safe integer. |
| `map` | `key` and `value`: types, both required. |
| Extension type | Members defined by the extension. |

Any type may add `nullable: true`; false is expressed by omission. Units, parameters and
types allow extension members; names of these members and of extension types use `x-`
followed by the whole-string name pattern in ADR-016. Other unspecified members are
invalid. Readers reject duplicate members and nonfinite binary64 numbers in extension
data, check uniqueness of IDs and parameter names and accept the ADR-015 JSON nesting
floor. Writers use RFC 8785 canonical JSON. The IDL describes representations, not program
data: step inputs and observations still use ADR-015.

## Why

Widths, signedness and lengths can guide a binding without making any language the default.
Keeping this information outside scenarios makes their observations usable by tools that
have no signatures and keeps representation choices outside the verification authority.

## Rejected alternatives

- Mandatory IDL for every unit: imposes a function model on unrelated domains.
- Infer signatures from recordings: examples cannot describe unobserved inputs or outputs.
- Encode representation constraints in scenario values: makes evidence depend on a binding.

## Consequences

- The neutral function vocabulary does not limit supported native types, domains or
  migrations. A tool may use its own interface metadata or component extensions without
  expanding the ATA core.
- The kernel verifies the declared observations, not signature conformance. A tool can
  supply a separate verifier for a signature-related claim (ADR-024).
