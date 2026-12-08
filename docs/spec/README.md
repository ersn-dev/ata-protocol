# ATA Open Specification

The ATA Open Specification defines an open, language-neutral standard for code migration across languages, frameworks, and other technologies, including authoritative verification against a user-approved migration contract.

## Specification Index

| Document | Description | Status |
| --- | --- | --- |
| [architecture.md](architecture.md) | Product scope, responsibilities, and architectural invariants | Accepted |
| [data-model.md](data-model.md) | Canonical value model, encoding, scenarios, observations, optional IDL, and migration contracts | Accepted |
| [tool-protocol.md](tool-protocol.md) | Tool manifests, operations, engine–driver JSON-RPC protocol, and agent context envelope | Accepted |
| [state-and-trust.md](state-and-trust.md) | Repository state, HMAC history, and decision trust boundary | Accepted |
| [verification.md](verification.md) | Comparison semantics, verification gate, kernel API, and cooperative scenarios | Accepted |
| [proposals/gate-policy-held-out.md](proposals/gate-policy-held-out.md) | Gate policy, evidence items, and held-out partition | Proposed |

## Stability

Open does not mean stable. The standard is open: it does not depend on the reference runtime, and anyone can implement it from the schemas, decisions, and conformance fixtures. A part is stable only once an ADR declares it so; until then, formats and protocols at version `0` or `draft` may change incompatibly through an ADR. Parts can stabilize in any order, as their use justifies. Public preview, a production-ready runtime, and a stable standard are separate milestones; reaching one does not imply another.

## Machine-Readable Contracts and Decision History

- **Schemas:** Hand-written JSON Schema (Draft 2020-12) definitions live in [../../schemas/](../../schemas/). Implementations derive their types from the schemas, never the reverse.
- **Conformance Fixtures:** Language-independent JSON test suites (`normative` and `reference-transcript` families) live in [../../conformance/](../../conformance/).
- **Decision History:** Rationale, context, and rejected alternatives for every architectural choice are recorded in [../decisions.md](../decisions.md) (historical full ADR texts are preserved at Git tag `archive/adr-era`).
