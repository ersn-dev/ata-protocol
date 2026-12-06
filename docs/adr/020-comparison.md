# ADR-020: Compare observations under a migration contract

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (portable selector index); awaiting approval
- Date: 2026-12-05

## Context

A scenario can have several observation points (ADR-016). Some behavior must be preserved,
some is allowed to differ or excluded, and some must meet a new expectation (ADR-027). The
kernel needs one comparison rule regardless of how the scenario ran or what it observed.

## Decision

**Contract document.** The kernel validates the same JSON document for proposal (ADR-019)
and comparison. It has `schema: "urn:ata-protocol:schema:contract:0"`, the opaque unit
`scope`, a positive integer `version`, `compare` with boolean `key_order` and `messages`,
and `rules`, a map keyed by stable rule ids using the shared name syntax (ADR-016).
Each rule has a `category` other than implicit `preserve`, and a `selector` with required
`path` and optional `scenario` (the exact scenario id). Only `must-change` and
`new-requirement` rules carry `expected`, which is required for both. `x-` members on
the document, settings, rule and selector are opaque metadata, not policy; entries of
`rules` are rule ids, not metadata members. The digest covers the whole canonical document,
including metadata. `scope` must equal the proposal scope (ADR-019) and, at comparison,
the gated scope (ADR-021). Adoption, approval and revision sequencing are governed by ADR-019.

**Without an approved contract.** When the trusted history has activated no contract for the
scope, the kernel compares as under a contract with no rules, `key_order` true and `messages`
true: every point is `preserve`, and nothing is permitted or excluded. The report states that
no contract is active. This is not a fallback for a contract that cannot be trusted or read.
A pending, rejected or stale proposal never takes effect. A contract approved only in history
that is no longer authenticated (ADR-019) has no authority; the report marks it as
unauthenticated, not absent. An active contract whose object is missing or fails
verification is a state error, not an absent contract.

**Pair by `(scenario_id, point)`.** The kernel's plan supplies the expected pairs and their
declared components. Compare usable port observations at those pairs, not records paired by
arrival order or by execution step. A point is `not-run` when no valid engine reply covered
its scenario (not assigned, arm not reached or invocation failed). It is `missing` when its
scenario was assigned to an invocation that returned a valid reply but that reply contains no
usable record for the point, including every point of a scenario omitted from the reply or
reported as failed (ADR-018). Extra, duplicate and unusable records are completeness failures
(ADR-021), not behavioral differences a contract can waive.

**Compare by ADR-015 type, without coercion.** Ignore `native` notes at every value node,
including map keys. Null, booleans, integers and strings compare exactly; bytes compare bytewise.
Binary64 floats compare by value, with all NaNs equal and negative zero distinct from positive
zero. Lists compare by length and position. Pair map entries by canonical key text with native
notes removed, pairing occurrences of the same comparison key in entry order. The approved
contract's `key_order` setting controls whether the relative order of paired entries also
matters. The setting does not change map-key identity.

An extension value compares equal only to one with the same ADR-015 tag and identical
RFC 8785 canonical payload text. The payload is opaque: a member named `native` inside it is
data, not a note. A tool can reuse or configure native conversion so both sides encode
shared semantics before evidence reaches the kernel (ADR-018). Conversion takes a native
value, not an expected/actual pair, and does not decide equality. This gate uses no custom
comparator. P2a/H12 exercised equality and inequality of tool-defined extension values with
one driver and independently configured codecs. It also showed that encoding alone cannot
express a tolerance: any single-value encoding has boundaries where arbitrarily close values
compare unequal. This decision provides no tolerant or domain-specific equivalence; the
optional comparator in ADR-015 remains a separate, later decision.

Compare a return with a return and an error with an error. Error `kind` compares exactly;
ignore error `native` notes. With the approved contract's `messages` setting enabled, also
compare messages, distinguishing absent from empty. Use the same settings for comparisons
against a baseline or an approved expectation. Other declared components, including extension
components, compare as values.

**Apply the approved contract.** Each rule selects a whole point or a subtree. A path starts
with `<point>:$`; an optional `.name` selects a declared component. An `x-` component name
is read whole, including dots, up to `[` or `{` or the end. For the standard `result`
component `.ok` or `.error` selects a branch; `.kind` or `.message` can follow `.error`.
Within an ADR-015 value only `[n]` (zero-based list index in canonical decimal, at most
2^53 − 1; a larger index is a malformed selector) and `{canonical key}` (map entry) are
allowed, e.g. `after-call:$.result.ok{"k"}`. Parse the
canonical key as JSON, not by scanning to the first closing brace. Use one whole-string
semantic parser for selectors and diagnostics; reject noncanonical keys, malformed
segments and trailing junk. Selectors cannot address native notes or opaque payload members.

An exact scenario selector must name a scenario and point in scope. At proposal, in scope
means declared by the scope's trusted baseline set or by a scenario record the proposal
addresses (ADR-019); at the gate, the rule applies only if that scenario is selected.
Without a scenario id, the selector covers every selected scenario declaring that point,
including held-out scenarios, but does not select scenarios itself. Match parsed segments,
not string prefixes.
Reject overlapping rules and selectors that cannot resolve uniquely, including entry paths
whose note-free key is not an ADR-015 key or occurs more than once in either observation
or the expectation. A permission or exclusion applies at a location that resolves in the
baseline or the port observation; with no such location it grants nothing and is reported
as unapplied. A rule only covers differences at or below its path: ignoring an
element does not hide a length difference at its list, and changing a child's expectation
does not hide a type or order difference at its parent.

| Category | Check and outcome |
| --- | --- |
| `preserve` | Compare the remainder against the baseline: `match` or `mismatch`. |
| `may-differ` | Permit baseline differences at a selected subtree below the point root and report them as `differs-as-allowed`. If equal, report `match` under this category, not verified preservation. |
| `out-of-scope` | List the exclusion as `out-of-scope`; do not compare the excluded behavior or count it as verified. |
| `must-change` | For an exact scenario and point with a baseline, compare the port at the selected path with the approved expectation: `meets-new-expectation` or `mismatch`. The baseline subtree may be absent. Warn if the expectation compares equal to the baseline; difference from the baseline alone does not pass. |
| `new-requirement` | For an exact scenario without a baseline, assert the entire observation: `meets-requirement` or `mismatch`. Every point of such a scenario needs a root requirement or a root exclusion. |

An expectation is an observation whose selected subtree, including the root when selected,
is the assertion. The asserted path must resolve in `expected`. Evaluate every applicable
assertion for a selected point independently of baseline differences. If the port record is
usable but the asserted path is absent, report `mismatch` with a `missing` difference at
that path, including when the path is absent from the baseline too. An unselected scenario
is not tested. A root expectation must have exactly the declared components; for a subtree,
siblings carried to locate it are not assertions. A direct message selector is invalid with
messages disabled. The original observation, user expectation and port observation remain
separate evidence sources. Do not accept individual mismatches outside the approved contract.

**Report differences** in kernel plan order, with an outcome for each applicable rule and one
for any default preserve remainder. An explicit outcome includes the rule id and selector
path. A difference has `path`, `kind` and optional `expected` and `actual` canonical JSON
texts. Omit an absent side rather than serializing it as `null`; omit native notes from value
details. `expected` is from the baseline or the expectation, whichever is being compared.
Report `type`, `value`, `missing`, `extra`, `length`, `error_kind` and `message` differences.

Report result differences first, then other components in declaration order. For lists,
report length first, then compare shared positions. For maps, report at most one `value`
difference at the map itself for either a required order difference or a difference beneath
an entry that has no unique canonical-key path. Do not emit entry-level diagnostics for such
entries; retain the original records for review. Omit a value detail if removing native
notes makes it invalid under ADR-015. Report other entry differences in expected order,
then extras in port order. A return versus an error reports `error_kind` at
`<point>:$.result`, with sides `"ok"` and `"error"` as JSON texts. Different error kinds and
messages use `<point>:$.result.error.kind` and `<point>:$.result.error.message`, respectively.

## Why

An explicit equality rule lets independent implementations reach the same verdict. Point
identity gives precise diagnostics without exposing execution shape to the kernel. Scoped
encoding lets new native types participate without adding domain rules to the authority.

## Rejected alternatives

- Compare serialized observations: native notes, representation choices and unobserved
  order or messages would create false differences.
- Let a codec or verifier decide whether an observation matches: the tool could grade itself.
- Replace the baseline with an expectation: a successful change would obscure what changed.

## Consequences

- A point can contribute to several category outcomes; exclusions and permissions do not
  count as verified preservation.
- A codec that collapses observable distinctions limits what a verdict can claim. Codec
  identities and files are bound to evidence (ADR-021, ADR-025); they do not extend the
  kernel's comparison rules.
