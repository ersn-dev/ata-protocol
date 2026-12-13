# ATA Verification, Comparison, and Kernel API

- **Status:** Accepted
- **Source ADRs:** ADR-006, ADR-008, ADR-020, ADR-021, ADR-022, ADR-026, ADR-029; Section 6.6 is Proposed under ADR-030

This specification defines cooperative scenario management, authoritative kernel comparison under a migration contract, the verification gate over bound evidence, and the core kernel API semantics.

---

## 1. Authoritative Boundary (ADR-006, ADR-008)

- When scenario recording or replay is applicable, execution runs **outside** the kernel on either side and emits canonical observations (ADR-016). Converting native values to ADR-015 encoding is not comparison.
- The kernel alone performs the authoritative comparison and comparison-time normalization. Diagnostic runs and external evidence items do not replace the kernel's comparison.
- A unit becomes `verified` **only** through a passing kernel `gate` event — never by trusting an agent or tool claim.

---

## 2. Cooperative Scenario Management (ADR-026)

| Responsibility | Authority |
| --- | --- |
| Scenario production | Anyone: the tool, the user, existing tests, real usage capture, fuzzers, or checkers. |
| Pool and provenance | ATA; every scenario carries its producer's identity, version, and seed. |
| Selection | A project or user policy; the tool proposes, the user pins. |
| Partition into visible and hidden | The kernel only, from a kernel-private secret seed, committing a digest of the hidden set. |
| Execution | The runner and drivers. |
| Baseline acceptance and verification | The kernel, with user-approved exceptions in the migration contract. |

### 2.1 Scenarios, Translators, and Baseline Kinds

- A scenario consists of steps (opaque actions interpreted by drivers) and named observation points; a single function call is a one-step scenario. An interface description (IDL, ADR-017) is optional.
- When platforms realize the same behavior with different step sequences, scenarios may be written at a behavior level and expanded by each side's driver via a translator configured in its `slots`. Translators are evidence-affecting code: their identities and files must be bound to the verdict ([Tool Protocol](tool-protocol.md)).
- **Baseline kinds:**
  - `reproduced`: recorded from re-executable scenario inputs on the original.
  - `observed`: captured passively and not re-executable on the original.
  `reproduced` and `observed` baselines are distinct and must be reported as such.
- **Target exclusion in baselines:** A baseline's identity excludes the target, whereas the gate context includes it. Reusing a baseline across targets is a capability, never a requirement; tools may record target-specific scenarios.
- **Independence layers:** Verification independence comes in layers: a hidden subset, fresh cases generated at gate time, an independent generator, and execution isolation. Hidden partitioning is not mandatory for every migration; gate policy specifies which layers a unit requires, and the evidence report states which layers were actually used.

---

## 3. Comparison Under a Migration Contract (ADR-020)

### 3.1 Contract Document

The kernel validates the exact same JSON migration contract document at proposal ([State and Trust](state-and-trust.md)) and comparison:

- `schema`: `"urn:ata-protocol:schema:contract:1"`
- `unit`: opaque unit ID; must equal the proposal unit and, at comparison, the gated unit.
- `revision`: positive integer (`>= 1`).
- `compare`: object with required boolean `key_order`, required boolean `messages`, and optional boolean `error_native` (defaults to `true` when omitted).
- `rules`: map keyed by stable rule IDs using the shared name syntax (`^[a-z0-9][a-z0-9._-]*$`).
  - Each rule has `category` (one of `may-differ`, `excluded`, `must-change`, `new-requirement`; never implicit `preserve`) and `selector` (required `path`, optional exact `scenario` ID).
  - Only `must-change` and `new-requirement` rules carry `expected` (an observation object), which is required for both.
- `x-` extension members are permitted on the document, `compare`, each rule, and each selector; they are opaque metadata, not policy. Entries of `rules` are rule IDs, not metadata members.
- The contract's canonical digest covers the entire canonical document, including `x-` metadata.

### 3.2 Absence or Untrusted State of a Contract

- **No approved contract active:** When trusted history has activated no contract for the unit, the kernel compares as under a contract with empty `rules`, `key_order: true`, `messages: true`, and `error_native: true` — every observation point is `preserve`, and nothing is permitted or excluded. The report must state that no contract is active.
- **No fallback for errors or lost trust:**
  - A pending, rejected, or stale proposal never takes effect.
  - A contract approved only in unauthenticated history has no authority; the report must mark it unauthenticated, not absent.
  - An active contract whose stored object is missing or fails canonical/digest verification is a state error, not an absent contract.

### 3.3 Pairing and Completeness Semantics

- The kernel's frozen plan supplies the expected `(scenario_id, point)` pairs and their declared components.
- Compare usable target observations at those pairs — never records paired by arrival order, execution step index, or IDL parameter.
- **Missing vs. not-run:**
  - `not-run`: no valid runner reply covered the point's scenario (not assigned, arm not reached, or runner invocation failed).
  - `missing`: the scenario was assigned to an invocation that returned a valid reply, but that reply contains no usable record for the point — including every point of a scenario omitted from the reply or reported in `failures`.
- Extra, duplicate, and unusable observation records are completeness failures, not behavioral differences that a contract can waive.

### 3.4 Value Comparison Semantics

Comparison operates by ADR-015 value type without implicit coercion:

- Ignore `native` notes at every value node, including map keys.
- `null`, booleans, integers (`$int`), and strings compare exactly; `$bytes` compare bytewise.
- Binary64 `$float` values compare by IEEE-754 value, except that all `NaN` values compare equal to one another and `-0.0` is distinct from `+0.0`.
- Lists compare by length and element position.
- Maps pair entries by canonical key text with `native` notes removed, pairing multiple occurrences of the same comparison key in entry order. The approved contract's `key_order` setting controls whether the relative order of paired entries also matters; `key_order` does not change map-key identity.
- **Extension values:** An ADR-015 extension value compares equal only to one with the exact same tag and identical RFC 8785 canonical payload text. The payload is opaque: a member named `native` inside an extension payload is data, not a note. This comparison rule includes no custom or tolerant comparator.
- **Result and components:** Compare a return (`ok`) with a return and an error (`error`) with an error. Error `kind` compares exactly (ignoring value-level `native` notes). When `error_native` is `true`, also compare `result.error.native` (distinguishing absent from any string). When `messages` is `true`, also compare error `message` (distinguishing absent from empty). Apply the same `key_order`, `error_native`, and `messages` settings whether comparing against a baseline or against an approved `expected` observation. Other declared components (including `x-` extension components) compare as ADR-015 values.

### 3.5 Selector Syntax and Resolution

- A selector `path` begins with `<point>:$`.
- An optional `.name` selects a declared component. An `x-` component name is read whole, including dots, up to `[`, `{`, or end-of-string.
- For the standard `result` component, `.ok` or `.error` selects a branch; `.kind`, `.native`, or `.message` may follow `.error`.
- Inside an ADR-015 value, only `[n]` (zero-based list index in canonical decimal, at most `2^53 - 1`; larger indices are malformed) and `{canonical key}` (map entry) are permitted, e.g., `after-call:$.result.ok{"k"}`.
- Parse `{canonical key}` as JSON rather than scanning to the first `}`. Use a single whole-string semantic parser for selectors and diagnostics; reject noncanonical keys, malformed segments, and trailing characters. Selectors cannot address value-level `native` notes or members inside opaque extension payloads.
- **Scoping and uniqueness:**
  - An exact `selector.scenario` must name a scenario and point of the unit (at proposal: declared by the unit's trusted baseline set or by a scenario record listed in the proposal's `new_requirement_scenarios`; at gate: applies only if that scenario is selected).
  - A selector omitting `scenario` covers every selected scenario declaring that point (including hidden scenarios), without itself selecting scenarios.
  - Match parsed path segments, never string prefixes.
  - Reject overlapping rules and selectors that cannot resolve uniquely — including entry paths whose note-free key is not an ADR-015 key or occurs more than once in either observation or the expectation.
  - A `may-differ` permission or `excluded` exclusion applies only when its location resolves in the baseline or the target observation; with no such location it grants nothing and is reported as unapplied.
  - A rule covers differences **only at or below** its selected path: ignoring a list element does not hide a length difference at the list, and changing a child's expectation does not hide a type or order difference at its parent.

### 3.6 Contract Categories and Expectations

| Category | Check and Reported Outcome |
| --- | --- |
| `preserve` | Default for any uncovered remainder: compare against baseline (`match` or `mismatch`). |
| `may-differ` | Permit baseline differences at a selected subtree strictly below the point root (`differs-as-allowed`). If equal, report `match` under `may-differ`, never verified preservation. |
| `excluded` | Exclude behavior at the selected path (`excluded`). Neither compared nor counted as verified; also exempts its locations from baseline reproduction at the gate. |
| `must-change` | For an exact scenario and point with a baseline, compare the target at the selected path with `expected` (`meets-new-expectation` or `mismatch`). The baseline subtree may be absent. Warn if `expected` compares equal to the baseline; differing from the baseline alone does not pass. |
| `new-requirement` | For an exact scenario without a baseline, assert the entire point observation against `expected` (`meets-requirement` or `mismatch`). Every point of a baseline-free scenario requires either a root `new-requirement` or a root `excluded` rule. |

**Expectation rules:**
- `expected` is an observation whose selected subtree (including the root when selected) forms the assertion; the asserted path must resolve inside `expected`.
- Evaluate every applicable assertion for a selected point independently of baseline differences. If the target record is usable but the asserted path is absent, report `mismatch` with a `missing` difference at that path — even when the path is also absent from the baseline.
- An unselected scenario is not tested.
- A root expectation must contain exactly the declared components; for a subtree expectation, sibling fields carried solely to locate the subtree are not assertions.
- A direct `.error.message` selector is invalid when `messages` is `false`; a direct `.error.native` selector is invalid when `error_native` is `false`.
- Original baseline, user expectation, and target observation always remain separate evidence sources. Never accept individual mismatches outside an approved contract.

### 3.7 Difference Reporting

Report points in kernel plan order, containing one outcome per applicable rule plus one for any default `preserve` remainder. Each explicit outcome includes its rule ID and selector path.

Each difference entry contains `path`, `kind` (`type`, `value`, `missing`, `extra`, `length`, `error-kind`, or `message`), and optional `expected` and `actual` canonical JSON text strings:
- Omit an absent side rather than serializing it as `null`; omit `native` notes from value details, and omit a value detail entirely if stripping `native` notes renders it invalid under ADR-015.
- `expected` comes from the baseline or the contract's `expected` observation, whichever is being compared.
- Ordering of differences within a point: `result` first, then remaining components in declaration order.
- Lists: report `length` differences first, then compare shared index positions.
- Maps: report at most one `value` difference at the map node itself for either a required `key_order` difference or a difference beneath an entry lacking a unique canonical-key path (do not emit entry-level diagnostics for non-unique key entries; retain original records for review). Report other entry differences in `expected` order, followed by extra target entries in target order.
- Return vs. error reports `error-kind` at `<point>:$.result` with `expected`/`actual` sides `"ok"` and `"error"` (as JSON text). Different error kinds and native error names report `error-kind` at `<point>:$.result.error.kind` and `<point>:$.result.error.native`, and different messages report `message` at `<point>:$.result.error.message` (in that order).

---

## 4. Verification Gate Over Bound Evidence (ADR-021)

Only the kernel can establish that a migration unit is `verified`.

### 4.1 Binding the Attempt

- The kernel resolves the enrolled unit, the active user-approved migration contract (if any), and any baseline publications trusted under [State and Trust](state-and-trust.md).
- Running a gate never recovers history or adopts a baseline. Apply baseline-free eligibility rules strictly (including after recovery); no missing baseline may be silently reclassified as absent.
- Baseline set identity is original-only; contract `unit` must equal the gated unit. Without an active approved contract, compare under the strict default (Section 3.2), state that no contract is active, and mark any contract approved only in unauthenticated history as unauthenticated rather than absent.
- **Gate context digest:** Compute the `sha256:` canonical digest (ADR-015 item 9 for JSON; raw bytes for files) binding:
  - Enrolled unit and pinned session (including selected `target`),
  - Original and target revisions,
  - Component identities (`{name, version, digest}`),
  - User-pinned selection and gate policy,
  - Immutable arm plan,
  - Applicable artifact digests: `manifest`, approved `contract`, `baseline-set`, `scenario-pool`, and every execution input bound under [Tool Protocol](tool-protocol.md) (`files`, `lock_files`, prepared `artifacts`, and designated `target-artifact`).
- Bind the artifacts selected for actual execution, never candidate files or version labels. Reject unresolved inputs, unknown references, or colliding binding names. Recheck all bindings and approval state before publishing a passing gate.

### 4.2 Freezing Selection

- Select from the deduplicated scenario pool under the user-pinned policy, including any fresh cases generated for this gate.
- Hidden partitioning follows the kernel policy rules (Section 6); all observation points of a scenario belong to the same arm.
- Freeze the point and component plan before target replay. Producer seeds are provenance only, never partition seeds.
- The runner and drivers receive scenario inputs and capture declarations only — never arm labels, baseline observations, expectations, or pool provenance links.
- Report the independence layers required by policy and, separately, those actually used; a gate cannot pass without every policy-required layer.

### 4.3 Mandatory Kernel Checks

External evidence items and policy checks add claims; they never replace or clear any kernel check. None of the following checks are optional:

1. **Authority and bindings:** Verify authority and require all pinned inputs (including the active contract) to remain unchanged through completion.
2. **Baseline reproduction on original:** Have the host re-execute selected `reproduced` baseline inputs on `original`. Canonical point-keyed observations must match the recorded baseline **exactly**, except at locations excluded by an approved `excluded` rule for that `(scenario_id, point)`:
   - Resolve `excluded` selectors against both the recorded baseline and the re-executed original under Section 3.5; an ambiguous match in either grants nothing. No other contract category relaxes reproduction.
   - The exclusion covers only value comparison: reproduction still requires exactly one usable record for each baseline `(scenario_id, point)` with its exact declared components.
   - Keep both baseline and reproduced records unmodified (exclusions edit no record, and values remain in canonical form).
   - Report each baseline's kind (`reproduced` vs. `observed`) separately from the reproduction check. Reproduction does not apply to passive `observed` captures, and an `observed` baseline cannot substitute after a reproduction failure.
3. **Target completeness:** Require exactly one valid target observation for each planned `(scenario_id, point)` with its exact declared components, including excluded points. No missing, duplicate, unexpected, or unusable observation may pass. Reject a runner reply reporting both failure and observations for the same scenario, or reporting a failure for an unassigned scenario. Execution failures are not behavior mismatches; failed scenarios render their points `missing`.
4. **Built-in comparison:** Perform authoritative comparison under the approved contract (or strict default). Comparing usable pairs may diagnose an incomplete attempt, but cannot make it pass.

**Verdict and non-vacuity:** Only the kernel issues the gate verdict. All applicable kernel checks, required arms, and policy-required checks must succeed. Under the non-vacuity rule, a gate report that evaluates no behavioral assertion (`preserve`, `must-change`, or `new-requirement` on a selected point) cannot pass.

### 4.4 Publishing the Attempt and Gate Freshness

- **Report and log publication:** The signed `gate` log event addresses the canonical report by digest. The report binds the gate inputs (`inputs_digest`), policy, and actual inputs, and addresses the frozen plan, full target observation records in receipt order, original replay records (when collected), baseline set, and approved contract (or records its absence).
- **Whole-record preservation:** Keep both sides' observation records whole — preserving every envelope member including `schema` and `x-` metadata, serialized per ADR-015 item 9. Neither side is projected for storage. Keep diagnostic projections separate from evidence sources, and never fill a missing replay record from a baseline or expectation.
- **Check statuses and counts:** Report each kernel check as `pass`, `fail`, `not-run`, or `not-applicable` (`not-applicable` means the check did not apply, never that it was skipped). For each arm, report point outcomes in plan order (including `missing` and `not-run`), with counts broken down by contract category and outcome status — never a single verified count. Report unexpected and duplicate observation keys in receipt order. Failed attempts provide reasons; warnings do not alter the verdict.
- **Admission vs. preflight failures:**
  - Requests refused before admission (invalid request, unknown unit, unauthenticated history) write no `gate` event.
  - After admitting a valid request for a known unit in trusted history, publish all failures — including preflight failures such as an unsatisfiable partition or unresolved required binding — as failed `gate` events. If the plan could not be built, omit its digest and record that it was not built; report unreached checks as `not-run`, include only resolved bindings, omit an incomplete context digest, and leave target records empty if no replay was reached. Never invent a digest for an unresolved artifact or claim an unbuilt plan ran.
  - A committed failed `gate` event supersedes any earlier pass; failure to publish the event is an operation error, not a committed verdict. Publication of hidden evidence follows the hidden publication rules (Section 6.5).
- **Gate freshness:** Derive unit status per [State and Trust](state-and-trust.md). A passing gate remains current only while its report and evidence resolve by digest, its `inputs_digest` matches current inputs, selection, and policy, and the baseline publications and contract approval it used remain current and trusted. Revalidate against the attempt's stored plan rather than resampling at status time. Any intervening baseline publication invalidates the gate, even if the bytes are identical. Diagnostic comparisons never publish a verdict.

---

## 5. One Kernel API (ADR-022)

One kernel API owns migration state, comparisons, and the verification gate, regardless of caller (CLI, orchestrator, MCP server, or custom workflows). All clients share the same validation and publication rules; only the local user decision channel holds decision authority.

| Operation | Core Semantics |
| --- | --- |
| `record`, `baseline` | Publish or read original evidence as an immutable baseline set keyed by `(scenario_id, point)` (not a single trace or positional cases). A baseline reference identifies the immutable set, not its approval status. |
| `propose_contract`, `propose_policy` | Submit a candidate migration contract (`set-contract`) or gate policy (`set-policy`) and review reason for a unit. The kernel validates the candidate and binds the current `prior_contract_digest` or `prior_policy_digest` and exact candidate digest to the stored proposal. |
| `proposal`, `decide` | Retrieve a proposal and its digest for review; `approve` or `reject` that exact proposal through the local user decision channel only. Only a trusted, current approval activates the candidate. MCP and orchestrators may propose, never decide. |
| `compare`, `gate` | Return or address a point-keyed comparison (one evidence arm) broken down by contract category (`preserve`, `may-differ`, `excluded`, `must-change`, `new-requirement`). `gate` evaluates the built-in checks and any evidence items the policy requires and is the sole path that publishes a trusted verdict; `compare` is diagnostic and never a gate. |
| `status` | Return derived unit status (`discovered`, `recorded`, `verified`) and reasons, never an independent client verdict. |
| `recover` | Start a new trusted history suffix after lost authority, through the local user decision channel only. MCP and orchestrators cannot recover. |

**Shared API invariants:**
- One-point and multi-point scenarios share the exact same observation keys and report structure.
- Reports keep baseline, expectation, and target observations strictly separate.
- Missing observations, unrun observation points, and execution failures are never reported as behavior mismatches; an `excluded` exclusion is never a verified match.
- There are no case-level waivers: all approved exceptions belong to the migration contract.
- API views return only artifact references and projections permitted by hidden publication policy.
- This defines operational semantics rather than a frozen wire schema or error-precedence table for operations outside the core verification slice; it does not prescribe runner–driver execution, tool commands, or `urn:ata-protocol:schema:agent-context:0`.

---

## 6. Gate Policy, Evidence Items, and Hidden Partition (ADR-029)

### 6.1 Gate Policy Document and Approval (`set-policy`)

- A gate policy document (`urn:ata-protocol:schema:policy:1`) declares:
  - `schema`: `"urn:ata-protocol:schema:policy:1"`
  - `unit`: opaque unit ID; must equal the proposal unit and, at gate time, the gated unit.
  - `revision`: positive integer (`>= 1`).
  - Optional `hidden_count`: non-negative integer count of scenarios to hide (defaults to `0` when omitted or when no policy is active).
  - Optional `checks`: map of required external checks keyed by check IDs in shared name syntax (`^[a-z0-9][a-z0-9._-]*$`).
  - Optional `x-` opaque extension metadata members.
- Gate policy adoption (`set-policy`) follows the same local decision authority and lifecycle rules as migration contracts ([State and Trust](state-and-trust.md)):
  - Any caller may submit `propose_policy`, which validates the candidate policy, binds `prior_policy_digest` (`null` on first adoption) and `policy_digest`, and stores the proposal. Every subsequent revision must increment the active policy `revision` by `1`.
  - Only a trusted `approve` through the local user decision channel activates the candidate policy.
  - Any change to the active policy invalidates prior gate verdicts. When no approved policy is active, the kernel evaluates with `hidden_count: 0` and no configured checks.

### 6.2 Hidden Partition

- If the gate policy requires a hidden subset, the kernel samples the required number uniformly from the distinct eligible `scenario_id`s without replacement, using a kernel-private random seed. The remaining selected scenarios constitute the visible arm.
- Draw the partition once per binding of unit, active policy digest, active contract digest (or its absence), trusted baseline set digest (or its absence), and the set of eligible `scenario_id`s. Persist it in kernel-private storage (Section 6.5) and reuse it for every later gate and agent-facing view under the same binding.
- Only a change to one of those bound inputs (a user-approved policy or contract, a different trusted baseline set, or a changed eligible set) may draw a new partition. A repeated gate, a failed or aborted attempt, or a hidden failure never does, so repeated gating cannot reveal a different visible complement each time. A persisted partition that cannot be read or validated is a state error, never a reason to draw again.
- An unsatisfiable partition fails the gate.
- All observation points of a scenario belong to the same arm.
- Commit the digest of the canonical array of sorted distinct hidden `scenario_id`s before target replay begins. Producer seeds are provenance only, never partition seeds.
- Report the independence layers actually used separately from those required by policy (Section 2.1, Section 4):
  - Whether the committed hidden arm was used or `not-run`;
  - Whether cases used were generated at gate time;
  - Whether execution isolation was used.
- An archived draw does not count as fresh. Fresh scenarios obey the exact same baseline and contract requirements as any other scenario.
- A gate cannot pass without all layers required by policy.

### 6.3 Evidence Items and Configured Checks

- Gate input is a list of evidence items (`urn:ata-protocol:schema:evidence:1`), each carrying:
  - `kind` (`differential`, a standard check kind from Section 6.6, or an `x-` kind), `claim` (descriptive, never executable policy), `scenarios_digest` (addressing the canonical array of sorted distinct `scenario_id`s covered by the claim), `checker`, `bound`, and `status`,
  - Plus `check` on every item produced by an externally invoked checker.
- Resolve the scenarios that `scenarios_digest` covers, the checker's pinned `{name, version, digest}` identity ([Tool Protocol](tool-protocol.md)), and every applicable input binding. A stale or invalid item cannot satisfy a check.
- The gate policy's `checks` map uses check IDs in shared name syntax (`^[a-z0-9][a-z0-9._-]*$`) as keys. Each check entry specifies:
  - `kind`: `differential`, a standard check kind (Section 6.6), or an `x-` kind.
  - `checker`: `{name, digest}`, the key under `components.checkers` and the identity digest the user approves. The identity covers the checker's declared configuration ([Tool Protocol](tool-protocol.md)), so editing its command, slots, inputs or files changes the digest. When the target declares another digest for `name`, the host does not invoke the checker and the check fails; using a changed checker requires a new policy revision. The declared `version` is part of the digested entry and is carried in the evidence item's `checker` identity, but the policy pins `{name, digest}` only: a version change is a digest change.
  - `scenarios`: either `"selection"` (the entire frozen selection) or an explicit `scenario_id` set pinned in the policy before partitioning. It must not be derived from arm membership, so the IDs sent to the checker never reveal the hidden complement.
  - `bound`: binding names ([Tool Protocol](tool-protocol.md)).
- The host invokes each configured check once, stamps the resulting item's `check` field with its check ID, and records the result for that invocation.
- Only that stamped item can satisfy a required check: it must be a single valid `pass` item matching that check ID, `kind`, pinned `checker` identity, `scenarios_digest`, and `bound` inputs. A result from a different check or conflicting results cannot satisfy it; submitted items without `check` add claims only.
- Items that cover hidden scenarios follow the hidden publication rules in Section 6.5.
- Report `pass`, `fail`, or `not-run` for configured checks.
- Tool-specific evidence uses `x-` kinds and adds claims only, never comparison semantics or authority. `differential` denotes baseline comparison under the approved contract; an external claim of kind `differential` never substitutes for the kernel's own built-in comparison. A standard check kind (Section 6.6) fixes what a passing item claims; like an `x-` kind, it adds a claim and never clears or replaces a kernel check.

### 6.4 Invoking a Configured Check

- Invoke each check required by policy once using its pinned command and the one-shot operation command framing ([Tool Protocol](tool-protocol.md)).
- Send on stdin:
  - `schema`: `"urn:ata-protocol:schema:checker-request:0"`
  - `check`: check ID
  - `kind`: check kind
  - `checker`: pinned `{name, version, digest}` identity
  - `scenario_ids`: authorized `scenario_id`s in canonical set order (never send arm/partition membership)
  - `bound`: required `bound` digest map
  - `slots` and `bindings`: the checker's configured slots and resolved bindings
- The reply on stdout is `{"ok":{"claim":"…","status":"pass"}}` or status `"fail"`.
- The host binds that single reply to this invocation's check ID, `kind`, `checker` identity, `scenarios_digest`, and input bindings. The invoked program cannot relabel its result; command errors fail the invocation and never satisfy the check.

### 6.5 Hidden Publication

- Keep the full report, frozen plan, and any revealing artifacts kernel-private while hidden evidence stays unpublished by policy.
- Persist hidden artifacts only in kernel-private external storage outside `.ata/`, never under `.ata/objects/` or addressed from `.ata/log.jsonl`.
- The public report exposes only counts, the hidden commitment digest, and reached or `not-run` status for that arm, with non-revealing reasons if needed.
- Never expose hidden `scenario_id`s, point-level details, or object addresses that allow a caller to resolve hidden items through another view. An agent-facing view may omit even counts and show only a general hidden failure.
- An agent-facing diagnostic view hides the partition persisted for the current binding; while no partition has been drawn for that binding, it shows no point.
- An early abort does not release the hidden set.
- A public scenario body or baseline can be used to test hidden membership, not secret inputs. If policy requires secret inputs, select only eligible inputs that have not been disclosed, and withhold revealing baseline, contract, and proposal artifacts as well as gate and status details.

### 6.6 Standard Check Kinds (Proposed, ADR-030)

- **Status:** Proposed; not implemented. The schemas accept the kind names and the checker `kinds` declaration ([Tool Protocol](tool-protocol.md) §2.5); the reference policy reader and host still accept only `differential` and `x-` kinds.

A standard check kind is a check whose name and meaning ATA defines and every tool implements in its own language, so a gate policy that requires it applies with any tool. ATA defines the claim; detecting a violation needs the language and stays with the tool's checker.

- **Registry:** the standard kinds are exactly those in the table below. Their names never start with `x-`; adding, renaming or changing the claim of a kind is a spec change.
- **What a kind fixes:** its claim (what a `pass` item asserts), the side it reads, the binding names its policy check must list in `bound`, and its conformance bug classes. A checker's `claim` text describes its result; it cannot narrow or widen the kind's claim.
- **Claim scope:** a claim covers the inputs bound in the check's `bound` and the scenarios its `scenarios` names, and nothing else. Code the target reaches only through unbound dependencies is outside the claim.
- **Required bindings:** a policy check of a standard kind must list the binding names its kind requires; policy validation refuses it otherwise. *Target input* means at least one of `file.<key>`, `prepared.<key>` or `target-artifact`; *original source* means at least one `file.<key>`. The kernel checks only that the names are present: which file belongs to which side is the checker's reading, which the user reviews when approving the policy.
- **Checker declaration:** the host invokes a checker for a check of a standard kind only when the pinned checker entry declares that kind in `kinds` ([Tool Protocol](tool-protocol.md) §2.5); otherwise it does not invoke the checker and the check fails. `kinds` is part of the declared entry, so the policy's pinned digest covers it.
- **Conformance:** for each kind, the bug classes below are the minimum a checker must refuse. A tool supports a kind only when its checker fails every planted instance of every class of that kind and passes the tool's control instances ([Tool Protocol](tool-protocol.md) §2.5).
- **No parameters:** a policy check has no parameter slot, so a standard kind carries no threshold. A check that needs one, such as a size limit relative to the original, stays tool-specific (`x-`) and sets its threshold in the checker's `slots`.
- `differential` stays the kernel's built-in comparison (Section 6.3), and `x-` kinds stay tool-specific and add claims only.

| Kind | Claim of a `pass` item | Reads | Required `bound` | Conformance bug classes (each must yield `fail`) |
| --- | --- | --- | --- | --- |
| `no-recorded-answers` | The target computes its results; it does not look them up from the recorded baseline or from a copy of the recording. | Target, against baseline values | `baseline-set` and a target input | The target returns recorded results from an embedded table keyed by input. The target returns recorded results through literals spread across input-matching branches. The target embeds the recording file in its source or build output. The target reads the recording or the baseline at run time. |
| `no-original-invocation` | The target does not run the original implementation to produce its results. | Target | A target input | The target starts the original as a process, directly or through an interpreter or shell. The target loads the original as a library, module or embedded interpreter. The target forwards calls to a running original over a socket, pipe or other IPC. |
| `tests-not-reduced` | The target's test suite still holds every test in its monotone test baseline, each with its assertions. | Target, against its test baseline | A target input (the test files) | The target deletes a test. The target disables or skips a test. The target removes the assertions from a test while keeping it. |
| `error-paths-exercised` | Every operation of the unit that the original's source shows can signal an error has at least one checked scenario whose baseline records an error for that operation. | Original, against baseline values | `baseline-set` and original source | An operation signals an error directly and no checked scenario records it. An operation signals an error only through a helper it calls and no checked scenario records it. Error scenarios exist only outside the checked `scenarios`. |
| `no-abort-on-error` | The target's unit code reports failures as errors to its caller; it contains no reachable path that aborts the process or unwinds unrecoverably instead. | Target | A target input | The target aborts or panics explicitly on an error branch. The target aborts implicitly by unwrapping a failed result without a check. The target exits the process from unit code. The target aborts inside a helper that the unit calls. |

- Kernel comparison sees only the scenarios that run: an abort on an unexercised path goes unnoticed, and a target that answers from the recording or runs the original passes every scenario, hidden ones included. These kinds cover what comparison cannot see.
- Not yet fixed (ADR-030 open questions): whether a `no-recorded-answers` checker may receive baseline values of hidden scenarios, given that Section 6.3 and Section 6.5 forbid revealing arm membership; and where the monotone test baseline of `tests-not-reduced` lives and which binding name it takes.
