# ATA Verification, Comparison, and Kernel API

- **Status:** Accepted
- **Source ADRs:** ADR-006, ADR-008, ADR-020, ADR-021, ADR-022, ADR-026, ADR-029, ADR-030, ADR-031, ADR-033, ADR-034, ADR-035, ADR-036

This specification defines cooperative scenario management, authoritative kernel comparison under a migration contract, the verification gate over bound evidence, and the core kernel API semantics.

---

## 1. Authoritative Boundary (ADR-006, ADR-008)

- When scenario recording or replay is applicable, execution runs **outside** the kernel on either side and emits canonical observations (ADR-016). Converting native values to ADR-015 encoding is not comparison.
- The kernel alone performs the authoritative comparison and comparison-time normalization. Diagnostic runs and external evidence items do not replace the kernel's comparison.
- A unit becomes `verified` **only** through a passing kernel `gate` event — never by trusting an agent or component claim.

---

## 2. Cooperative Scenario Management (ADR-026)

| Responsibility | Authority |
| --- | --- |
| Scenario production | Anyone: the manifest, the user, existing tests, real usage capture, fuzzers, generators, or checkers. |
| Pool and provenance | ATA; provenance is optional and names a scenario's producer identity, version, and seed. A sealed scenario withholds its seed (`null`). |
| Selection | A project or user gate policy (`policy:1`); non-optional manifest defaults activate at `ata start` (ADR-029), and per-unit `set-policy` proposals are approved by the user or under decision mode `skip` (ADR-034). |
| Partition into visible and hidden | The kernel only, from a kernel-private secret seed, committing a digest of the hidden set. |
| Execution | The runner and drivers. |
| Baseline acceptance and verification | The kernel, with user-approved exceptions in the migration contract. |

### 2.1 Scenarios, Translators, and Baseline Kinds

- A scenario consists of steps (opaque actions interpreted by drivers) and named observation points; a single function call is a one-step scenario.
- When platforms realize the same behavior with different step sequences, scenarios may be written at a behavior level and expanded by each side's driver via a translator configured in its `slots`. Translators are evidence-affecting code: their identities and files must be bound to the verdict ([Protocol](protocol.md)).
- **Baseline kinds:**
  - `reproduced`: recorded from re-executable scenario inputs on the original.
  - `observed`: captured passively and not re-executable on the original. This kind is reserved: ATA reads it, but produces no `observed` baseline yet.
  `reproduced` and `observed` baselines are distinct and must be reported as such.
- **Target exclusion in baselines:** A baseline's identity excludes the target, whereas the gate context includes it. Reusing a baseline across targets is a capability, never a requirement; manifests may record target-specific scenarios.
- **Independence layers:** Verification independence comes in layers: a static hidden subset, sealed fuzzed scenarios that the final check makes and reveals on use (ADR-030), execution without the original (`--env local` temp-dir staging or `--env separate`), and precomputed fingerprint copy scan (ADR-031). Hidden partitioning and required sealed batches are not mandatory for every migration; gate policy specifies which layers a unit requires, and the evidence report states which layers were actually used.

---

## 3. Comparison Under a Migration Contract (ADR-020)

### 3.1 Contract Document

The kernel validates the exact same JSON migration contract document at proposal ([State and Trust](state-and-trust.md)) and comparison:

- `schema`: `"urn:ata-protocol:schema:contract:1"`
- `unit`: opaque unit ID; must equal the proposal unit and, at comparison, the gated unit.
- `revision`: positive integer (`>= 1`).
- `compare`: object with required boolean `key_order`, required boolean `messages`, and optional boolean `error_native` (defaults to `true` when omitted).
- `new_requirement_scenarios` (optional): scenarios without an original baseline ([Data Model](data-model.md) §3).
- `rules`: map keyed by stable rule IDs using the shared name syntax (`^[a-z0-9][a-z0-9._-]*$`).
  - Each rule has `category` (one of `may-differ`, `match-type`, `excluded`, `must-change`, `new-requirement`; never implicit `preserve`) and `selector` (required `path`, optional exact `scenario` ID).
  - Only `must-change` and `new-requirement` rules carry `expected` (an observation object), which is required for both.
- `x-` extension members are permitted on the document, `compare`, each rule, and each selector; they are opaque metadata, not policy. Entries of `rules` are rule IDs, not metadata members.
- The contract's canonical digest covers the entire canonical document, including `x-` metadata.

### 3.2 Absence or Untrusted State of a Contract

- **No approved contract active:** When trusted history has activated no contract for the unit, the kernel compares under the manifest's combination defaults for `(unit.source, session.target)` ([Protocol](protocol.md) §2.1) — `targets.<R>.sources.<S>.compare` (or the all-exact default `key_order: true`, `messages: true`, `error_native: true` when omitted) and any scenario-less non-root `targets.<R>.sources.<S>.may_differ` rules (never `match-type`, `excluded`, `must-change`, or `new-requirement`; a `match-type` rule always needs an approval, which a decision mode may give) — with every uncovered observation point defaulting to `preserve`. Precedence is: approved per-unit `contract:1` > session manifest defaults pinned at `ata start` > kernel all-exact fallback. An active approved unit contract replaces the manifest's combination `compare` and `may_differ` defaults. The report must state that no contract is active. The answer of the gate, which is not part of the `evidence:1` report, names the comparison settings in force, their source (active unit contract, manifest combination defaults, or all-exact default), and how many errors were checked by kind only.
- **No fallback for errors or lost trust:**
  - A pending, rejected, or stale proposal never takes effect in comparison, `reproduce`, or `gate` (while recording, `excluded` and `match-type` rules from current undecided `set-contract` proposals apply only to original-side stability and baseline reproduction checks; [State and Trust](state-and-trust.md) §5.1, §5.3).
  - A contract approved only in unauthenticated history has no authority; the report must mark it unauthenticated, not absent.
  - An active contract whose stored object is missing or fails canonical/digest verification is a state error, not an absent contract.

### 3.3 Pairing and Completeness Semantics

- The kernel's frozen plan supplies the expected `(scenario_id, point)` pairs and their declared components.
- Compare usable target observations at those pairs — never records paired by arrival order or execution step index.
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
- **Same type:** A `match-type` rule asks only whether both values have the same ADR-015 type: `null`, boolean, integer, float, string, bytes, list, map, or an extension with the same tag. The check is shallow: what is inside a list or map, its length included, is not compared.
- **Result and components:** Compare a return (`ok`) with a return and an error (`error`) with an error. Error `kind` compares exactly (ignoring value-level `native` notes). When `error_native` is `true`, also compare `result.error.native` (distinguishing absent from any string). When `messages` is `true`, also compare error `message` (distinguishing absent from empty). Apply the same `key_order`, `error_native`, and `messages` settings whether comparing against a baseline or against an approved `expected` observation. Other declared components (including `x-` extension components) compare as ADR-015 values.

### 3.5 Selector Syntax and Resolution

- A selector `path` begins with `<point>:$`.
- An optional `.name` selects a declared component. An `x-` component name is read whole, including dots, up to `[`, `{`, or end-of-string.
- For the standard `result` component, `.ok` or `.error` selects a branch; `.kind`, `.native`, or `.message` may follow `.error`.
- Inside an ADR-015 value, only `[n]` (zero-based list index in canonical decimal, at most `2^53 - 1`; larger indices are malformed) and `{canonical key}` (map entry) are permitted, e.g., `after-call:$.result.ok{"k"}`.
- Parse `{canonical key}` as JSON rather than scanning to the first `}`. Use a single whole-string semantic parser for selectors and diagnostics; reject noncanonical keys, malformed segments, and trailing characters. Selectors cannot address value-level `native` notes or members inside opaque extension payloads.
- **Scoping and uniqueness:**
  - An exact `selector.scenario` must name a scenario and point of the unit (at proposal: declared by the unit's trusted baseline set, by a trusted revealed batch that applies to it, or by a scenario record listed in the proposal's `new_requirement_scenarios`; at gate: applies only if that scenario is selected).
  - A selector omitting `scenario` covers every selected scenario declaring that point (including hidden scenarios), without itself selecting scenarios.
  - Match parsed path segments, never string prefixes.
  - Reject overlapping rules and selectors that cannot resolve uniquely — including entry paths whose note-free key is not an ADR-015 key or occurs more than once in either observation or the expectation.
  - A `may-differ` or `match-type` permission or an `excluded` exclusion applies only when its location resolves in the baseline or the target observation; with no such location it grants nothing and is reported as unapplied.
  - There are no wildcards. A rule names one path, so one for `[0]{"id"}` does not cover `[1]{"id"}`, and no rule covers files that get new names on every run.
  - A rule covers differences **only at or below** its selected path: ignoring a list element does not hide a length difference at the list, and changing a child's expectation does not hide a type or order difference at its parent.

### 3.6 Contract Categories and Expectations

| Category | Check and Reported Outcome |
| --- | --- |
| `preserve` | Default for any uncovered remainder: compare against baseline (`match` or `mismatch`). |
| `may-differ` | Permit baseline differences at a selected subtree strictly below the point root (`differs-as-allowed`). If equal, report `match` under `may-differ`, never verified preservation. |
| `match-type` | Permit another value of the same type (Section 3.4) at a selected value (`differs-as-allowed`, differences listed); if equal under the contract's comparison settings, report `match` under `match-type`, never verified preservation. Report `mismatch` when the type differs or only one side has a value. Unlike `may-differ`, it also relaxes baseline reproduction (Section 4.3). It permits and asserts nothing. |
| `excluded` | Exclude behavior at the selected path (`excluded`) from the verdict. Never counted as verified. What differs there is still listed (Section 3.7). Also exempts its locations from baseline reproduction at the gate. |
| `must-change` | For an exact scenario and point with a baseline, compare the target at the selected path with `expected` (`meets-new-expectation` or `mismatch`). The baseline subtree may be absent. Warn if `expected` compares equal to the baseline; differing from the baseline alone does not pass. |
| `new-requirement` | For an exact scenario without a baseline, assert the entire point observation against `expected` (`meets-requirement` or `mismatch`). A baseline-free scenario needs at least one `new-requirement`, and every one of its points requires either a root `new-requirement` or a root `excluded` rule, so excluding all of its points is refused. |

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
- **Accepted differences stay differences (ADR-034):** An outcome with a status other than `mismatch` also lists `differences` when the target differs from the baseline there and a rule or a comparison setting accepts it. For this list, the kernel compares the location with the baseline under exact settings (`key_order`, `messages` and `error_native` all `true`). The list never changes a status or the verdict:

  | Status | What `differences` lists |
  | --- | --- |
  | `differs-as-allowed` | Every difference at the path of the `may-differ` or `match-type` rule. |
  | `excluded` | Every difference at the excluded path. An excluded value may change on every run of the original itself, so a listed difference does not prove an error, and an empty list does not prove a match. |
  | `meets-new-expectation` | How the target, and so the expectation, differs from the original; or, when the target still matches the original under exact settings while a relaxed setting hides that it misses the expectation, how it differs from the expectation. |
  | `meets-requirement` | What only a relaxed comparison setting hides between the target and the expectation (empty when the target meets the expectation under exact settings). |
  | `match` | What only a relaxed comparison setting hides, for example another error message. |
- **Who accepted it:** Such an outcome names in `accepted_by` whose decision accepted the differences: `user`, the decision mode `auto` or `skip` ([State and Trust](state-and-trust.md) §6.4), or `tool` for a manifest default. A rule or a relaxed setting belongs to the approval that last added or changed it. A later approval by the user makes everything in that document the user's, since its review lists what a mode had accepted. When several decisions together accept the differences, a mode is named before `tool`, and `tool` before `user`. For example, when the target meets a `must-change` expectation only because a setting is relaxed, whoever relaxed that setting counts too.

---

## 4. Verification Gate Over Bound Evidence (ADR-021)

Only the kernel can establish that a migration unit is `verified`.

### 4.1 Binding the Attempt

- The kernel resolves the enrolled unit, its declared `source`, the active user-approved migration contract (if any), and any baseline publications trusted under [State and Trust](state-and-trust.md). If the unit's `source` is not accepted by `session.target` or does not match a pinned `session.source`, the kernel refuses the gate before admission with `unsupported_source` and writes no `gate` event. For a unit with a trusted baseline `B0`, its effective visible baseline is `B0` together with any `revealed-batch:0` objects referenced by `revealed_digest` on trusted `gate` events for which the baseline publication active at that gate has the same root as the active one ([State and Trust](state-and-trust.md) §5.3) in the trusted log suffix (ADR-030). `B0` includes added inputs.
- Running a gate never recovers history or adopts a baseline. Apply baseline-free eligibility rules strictly (including after recovery); no missing baseline may be silently reclassified as absent.
- Baseline set identity is original-only for the unit's `source`; contract `unit` must equal the gated unit. Without an active approved contract, compare under the manifest's combination `compare` for `(unit.source, session.target)` if declared or the all-exact default otherwise (Section 3.2), state that no contract is active, and mark any contract approved only in unauthenticated history as unauthenticated rather than absent.
- **Gate context digest:** `inputs_digest` is the `sha256:` canonical digest (ADR-015 item 9) of:
  - the enrolled unit,
  - the pinned session (including the selected `target` and the `snapshot` setting),
  - the identities of both sides (`manifest`, `version`, `name` and observation capabilities).
- **Other bindings** are separate members of the `gate` event and its report, each checked on its own: the original and target revisions, component identities, the gate policy, the plan, and the applicable artifact digests (`manifest`, approved `contract`, `baseline-set`, `scenario-pool`, and every execution input bound under [Protocol](protocol.md): `files`, `lock_files`, prepared `artifacts`, and the designated `target-artifact`).
- Bind the artifacts selected for actual execution, never candidate files or version labels. Reject unresolved inputs, unknown references, or colliding binding names. Recheck all bindings and approval state before publishing a passing gate.

### 4.2 Freezing Selection and Two-Phase Gate

- **Phase 1 (effective baseline, static hidden partition, and configured checkers):**
  - Select from the deduplicated scenario pool, without removed inputs ([State and Trust](state-and-trust.md) §5.4), and effective visible baseline (`B0 ∪ trusted revealed batches`) under the user-pinned policy.
  - Static hidden partitioning (`hidden_count`, Section 6.2) is drawn strictly over the root of `B0`, never over added inputs or revealed batches, so neither adding inputs nor revealing a sealed batch reshuffles the hidden partition. All observation points of a scenario belong to the same arm.
  - Freeze the Phase 1 point and component plan before target replay. Producer seeds are provenance only, never partition seeds.
  - Configured checkers (Section 6.3) receive the Phase 1 selection.
- **Phase 2 (sealed fuzzed scenarios, ADR-030):**
  - If Phase 1 fails, Phase 2 is short-circuited and reported as `independence.sealed.status: "not-run"`. Nothing is made and nothing is spent then.
  - If Phase 1 passes and Phase 2 is not disabled (Section 6.1), the kernel first gets its batches of sealed scenarios. One batch is made from the inputs that the unit started with: those of the root of `B0` that are still in `B0` (`made_from: "start"`). When `B0` holds inputs that were added later, another batch with the same minimum is made from those (`made_from: "added"`). When the unit has generators registered via `ata add "<cmd>" --as generator [--part UNIT]` (allowed on both generated `--old`/`--new` and hand-written manifests), an independent batch with the same minimum is made from them (`made_from: "generator"`). Because each origin is its own batch, neither an addition nor a generator ever thins out another batch, and a generator runs even when recorded inputs cannot be varied by `multiply`. Only the gate and `reproduce` make sealed scenarios (Section 5). Recording and adding inputs make none.
  - **Making a batch:** ATA varies the given inputs with the unified `multiply` input maker (replacing the older random fuzzer), using a fresh secret operating-system CSPRNG seed (no seed is recorded in provenance), and runs each new input twice on the original, at the `revision` of `B0`. `multiply` is structure-aware:
    - **HTTP requests (`action: "request"`):** preserves `method`, `bind` declarations, `{placeholder}` and `{{placeholder}}` templates, static route segments, and structural headers (`content-type`, `accept`, `host`, `content-length`, `authorization`, `connection`), while mutating query values, numeric or ID path segments, JSON body values, and custom header values without placeholders.
    - **CLI runs (`action: "run"`):** auto-varies data values (positional arguments, inline `--name=value` values, nonempty `stdin`, per-input `files`, and `env` values) while preserving option/flag names (such as `-v` or `--size`), likely subcommands (a leading lowercase token followed by more arguments), and arguments matching per-input `files` paths. Optional `fixed` and `vary` marks override the defaults per position (`fixed` locks an auto-varied position; `vary` forces an auto-fixed position to vary).
    - It skips every input that is already recorded, revealed, removed or stored for the unit, or that the active contract lists in `new_requirement_scenarios`. An input is kept when both runs are complete and equal; a `result.error` is an ordinary result. The two runs are compared like a baseline reproduction (Section 4.3), so only approved `excluded` and `match-type` rules of the active contract relax the comparison. Each kept input is stored with the original's result. The gate does not run it on the original a third time.
  - **Custom generators (`made_from: "generator"`):** Registered via `ata add "<cmd>" --as generator [--part UNIT]` on both generated (`--old`/`--new`) and hand-written (custom/HTTP) manifests.
    - **Command contract:** Each invocation receives `<count>` as its last CLI argument plus `ATA_SEED=<u64>` (a fresh secret operating-system CSPRNG `u64` per invocation in `ata --final` and `reproduce`, never stored in provenance; `0` in `ata diff`) and `ATA_COUNT=<count>`. It prints at most `<count>` JSONL input lines on stdout: plain CLI input lines or `scenario:0` bodies on generated CLI manifests, and `scenario:0` bodies on custom/HTTP manifests. Failures, timeouts, memory-limit violations, non-UTF-8 output, excess lines, empty output on the initial ask, or invalid JSONL fail cleanly naming the generator.
    - **Filtering and batch rules:** The generator batch shares the same minimum (30, `--strict`, or policy `batch_size`) and 30-second extra budget as `multiply` batches (Section 6.1). It skips already recorded, revealed, removed, stored, or `new_requirement_scenarios` inputs, and runs each unseen candidate twice on the original at the `revision` of `B0` under baseline-reproduction comparison rules (approved `excluded` and `match-type` rules apply), keeping complete and equal results.
    - **Digest binding and provenance:** ATA computes a deterministic `sha256:` content digest over the canonical JSON of the command words and every project-local file referenced by the command. Each kept scenario carries `provenance` with `{name: "generator.<short>", version: "custom", digest}` and `seed: null`, bound by the published `revealed-batch:0` object under `revealed_digest` in `evidence:1`.
  - **Stored first:** The kernel stores all new batches in kernel-private storage (Section 6.5) before the target runs any of them. It then freezes their plan, runs every stored batch completely on the target, and evaluates them together as one `"sealed"` arm under the active contract. It draws no selection, and nothing is left over.
  - **Interrupted check:** A check that was cut off after storing gives no second chance, because the next one runs the stored batches again. A stored `start` batch is reused as long as the root is the same. Stored `added` and `generator` batches are always run too. When the active baseline is no longer the one an `added` batch was made for, another `added` batch is made beside it.
  - **Inputs seen meanwhile:** A stored input is no longer unseen once a trusted addition to the unit has recorded the same `scenario_id`, or once the active contract lists it in `new_requirement_scenarios`. It is not run as a sealed one. For a new requirement the contract decides the expected result, not the original.
  - **Stored batch below the minimum:** Seen inputs can leave a stored batch below the minimum. So can a minimum that rose since it was made, by `--strict` or a new policy. Unless the batch is `exhausted`, a new one with the same `made_from` is then made beside it, and the inputs of both count together. A gate without the original cannot make one: its `independence.sealed.status` is `unavailable` and it fails, and the reason says to run `reproduce` again with the original. Nothing is revealed then.
  - **Revealed on use:** One immutable `urn:ata-protocol:schema:revealed-batch:0` object holds the entries of all batches that ran. `revealed_digest` on the `gate` log event and in `independence.sealed` addresses it. The entries permanently join the effective visible baseline for future gates and for the inputs that `ata inputs` shows, so every later gate runs them again.
  - **Too few inputs:** The size of a batch and the limits for making one are in Section 6.1. When a batch has fewer inputs than its minimum:
    - **ATA could have made more, but a limit was reached:** `independence.sealed.status` is `unavailable` and the gate fails. The reason names how many inputs were dropped because the original failed on them, how many because its two runs differed, and whether the time ran out. The batch is not stored, and neither is another batch made in the same check. Batches that an earlier check stored stay stored. No sealed scenario runs on the target in that gate, so `batch_size` and every `count` are `0`.
    - **No more different inputs exist:** every kept input runs, and the report says that all possible ones were tried (`exhausted`). The gate does not fail for the number. If inputs could be made but none was kept, the gate fails as above, unless all were tried before.
    - **All were tried before:** no more different inputs exist, nothing is left for the batch, and a trusted gate already revealed sealed scenarios of the unit under the active root. The gate does not fail for this batch, whatever was dropped now and also under an approved `batch_size >= 1`. When no other batch has an input to run, `independence.sealed.status` is `unavailable`, and the reason says that all possible inputs were already tried and that the revealed ones now run with the visible ones. `reproduce` stores that no more exist, so the same holds for a gate without the original.
    - **Nothing can be varied (and no generator is registered), or the unit has no baseline:** the status is `unavailable`. The gate fails for it only when an approved policy sets `batch_size >= 1`. Otherwise the report says that no secret input ran, and why (`secret-inputs` is `not-run`, Section 6.6).
  - **Every caller:** All this works in the same way for an agent. No agent-facing answer shows a stored input before it is used, how many are stored, or why a particular input was dropped.
- The runner and drivers receive scenario inputs and capture declarations only — never arm labels, baseline observations, expectations, or pool provenance links.
- Report the independence layers required by policy and, separately, those actually used; a gate cannot pass without every policy-required layer.

### 4.3 Mandatory Kernel Checks

External evidence items and policy checks add claims; they never replace or clear any kernel check. None of the following checks are optional:

1. **Authority and bindings:** Verify authority and require all pinned inputs (including the active contract) to remain unchanged through completion.
2. **Baseline reproduction on original and gate environments (ADR-031):** The gate runs in one of two environments: `--env local` (default) or `--env separate --authority <dir>`.
   - **`--env local` (default):** Re-executes selected `reproduced` baseline inputs on `original` — including previously revealed sealed scenarios — or reuses a current trusted `reproduce` event at the same `(unit, baseline_digest, original_revision)`. When baseline reproduction fails on `--env local` (for example, because a changing file is covered only by a rule of an undecided `set-contract` proposal), the kernel records `baseline_reproduction: "fail"` and its reason, **continues** to freeze the Phase 1 plan, prepare the target, and run Phase 1 replay, built-in comparison, and configured checkers (skipping Phase 2 sealed because Phase 1 already has a failure reason), and still publishes `passed: false`. Undecided rules still never take effect in comparison, `reproduce`, or `gate`. After Phase 1 passes, makes the missing sealed batches on `original` (Section 4.2), also when a `reproduce` event is reused. Stages a temporary directory holding only the target workspace, the manifest's `shared_files` and the manifest's bound files (omitting `original_files`, `.git`, and `.ata`), and executes Phase 1, Phase 2 (sealed, ADR-030), and copy scan inside that staged directory (`execution_isolation: {method: "temp-dir", original_absent_checked: true}` when `original_files` is non-empty).
   - **`--env separate --authority <dir>`:** Never loads or invokes the original side. Checks that every path declared in `original_files` is physically absent on disk (failing the gate if any exists), requires a trusted `reproduce` event matching `(unit, baseline_digest, original_revision)` in the trusted log suffix, makes no sealed scenario but runs the batches that `reproduce` stored (when nothing is stored, `independence.sealed.status` is `unavailable`, and the gate fails for it only when an approved policy sets `batch_size >= 1` and `reproduce` did not find that all were tried before), and runs copy scan against the event's precomputed `fingerprints_digest` without original source files on disk (`execution_isolation: {method: "separate", original_absent_checked: true}` when `original_files` is non-empty). CI setups using `--env separate` **must** keep the updated authority directory and `.ata/log.jsonl` across runs, so that batches that were already revealed do not run again as unseen ones.
     - **Interaction with decision modes (`ask`, `auto`, `skip`):** Under `ask`, proposals wait and leave `baseline_digest` and the matching `reproduce` event intact until the user decides. Under `auto` or `skip`, an accepted `set-contract` proposal preserves `baseline_digest` and reuses a matching `reproduce` event. Under `skip`, an accepted `set-policy` proposal preserves `baseline_digest` and reuses stored sealed batches if they still meet the policy minimum (otherwise failing the gate and pointing to `ata reproduce` with the original); an accepted `remove-inputs` or `re-record` proposal changes `baseline_digest` and invalidates the prior `reproduce` event until `ata reproduce` is run again.
   - **Absent `original_files`:** When `original_files` is omitted or empty in the manifest, the absent-original check (`original_absent_checked: false`) and copy scan report `not-applicable` — never `pass`.
   - **Reproduction comparison rules:** Whenever baseline reproduction runs (directly or via `reproduce`), canonical point-keyed observations must match the recorded baseline **exactly**, except where an approved rule for that `(scenario_id, point)` relaxes it: an `excluded` location is not compared, and at a `match-type` location only the type must still agree (Section 3.4). Only approved rules apply to `reproduce` and `gate`; `excluded` and `match-type` rules from undecided `set-contract` proposals apply only while recording ([State and Trust](state-and-trust.md) §5.1, §5.3), so the gate still counts those locations until the user approves the proposal. Reproduction covers every scenario of `B0`, added ones included, and pairs scenarios by `scenario_id`, never by their order in the pool:
     - Resolve `excluded` and `match-type` selectors against both the recorded baseline and the re-executed original under Section 3.5; an ambiguous match in either grants nothing. No other contract category relaxes reproduction.
     - Either rule covers only value comparison: reproduction still requires exactly one usable record for each baseline `(scenario_id, point)` with its exact declared components.
     - Keep both baseline and reproduced records unmodified (rules edit no record, and values remain in canonical form).
     - The recorded stdout of each source `required_commands` check ([Protocol](protocol.md) §2.1) must equal the stdout the baseline set records, unless the entry declares `version` or `pattern` and its check passes; otherwise baseline reproduction fails and names the prerequisite. No contract rule relaxes this.
     - Report each baseline's kind (`reproduced` vs. `observed`) separately from the reproduction check. Reproduction does not apply to passive `observed` captures, and an `observed` baseline cannot substitute after a reproduction failure.
3. **Target completeness:** Require exactly one valid target observation for each planned `(scenario_id, point)` with its exact declared components, including excluded points. No missing, duplicate, unexpected, or unusable observation may pass. Reject a runner reply reporting both failure and observations for the same scenario, or reporting a failure for an unassigned scenario. Execution failures are not behavior mismatches; failed scenarios render their points `missing`.
4. **Built-in comparison:** Perform authoritative comparison under the approved contract (or, when none is active, the manifest's combination `compare` if declared or the all-exact default; Section 3.2). Comparing usable pairs may diagnose an incomplete attempt, but cannot make it pass.

**Verdict and non-vacuity:** Only the kernel issues the gate verdict. All applicable kernel checks, required arms, and policy-required checks must succeed. Under the non-vacuity rule, a gate report that evaluates no behavioral assertion (`preserve`, `must-change`, or `new-requirement` on a selected point) cannot pass. A `match-type` rule is a permission, not an assertion, so it alone never makes a gate nonvacuous.

### 4.4 Publishing the Attempt and Gate Freshness

- **Report and log publication:** The signed `gate` log event addresses the canonical report by digest, carries `revealed_digest` whenever Phase 2 ran and revealed sealed scenarios, and sets optional `forced: true` (omitted when not forced; `forced: false` is invalid) on both the `gate` event and the `evidence:1` report when the run was forced with `--again` while nothing bound had changed. Only after that event is committed does the kernel remove the stored batches (Section 6.5). The report binds the gate inputs (`inputs_digest`), policy, and actual inputs, and addresses the frozen Phase 1 plan, the full target observation records of Phase 1 in receipt order (the sealed inputs and their results are in the revealed batch instead), original replay records (when collected), baseline set, and approved contract (or records its absence).
- **Whole-record preservation:** Keep both sides' observation records whole — preserving every envelope member including `schema` and `x-` metadata, serialized per ADR-015 item 9. Neither side is projected for storage. Keep diagnostic projections separate from evidence sources, and never fill a missing replay record from a baseline or expectation.
- **Check statuses and counts:** Report each kernel check as `pass`, `fail`, `not-run`, or `not-applicable` (`not-applicable` means the check did not apply, never that it was skipped). For each arm, report point outcomes in plan order (including `missing` and `not-run`), with counts broken down by contract category and outcome status — never a single verified count. Name the unit's `source`, the target prerequisite results (`required_commands`: each name of the session target's `required_commands` to `{"stdout"}`, omitted when it declares none), the manifest provenance (`origin`: `"installed"` or `"manifest"`, `reference`, `snapshotted`, optional `snapshot_digest`, `snapshot_replaced`, and `replacement_count` since `ata start`), the verification `mode` (`"default"` or `"strict"`), the `defaults` provenance (`contract`: `"approved" | "tool" | "default"`, `policy`: `"approved" | "tool" | "default"`, `checkers`: `"approved" | "tool" | "mixed" | "none"`), and the `decisions` behind the evidence (Section 4.5). (The comparison settings in force are in the answer of the gate, Section 3.2.) Report unexpected and duplicate observation keys in receipt order. Failed attempts provide reasons; warnings do not alter the verdict.
- **Admission vs. preflight failures:**
  - Requests refused before admission (invalid request, unknown unit, unauthenticated history) write no `gate` event.
  - After admitting a valid request for a known unit in trusted history, publish all failures — including preflight failures such as an unsatisfiable partition, an unresolved required binding, or a failed target prerequisite check, whose reason names the prerequisite — as failed `gate` events. The report's `required_commands` member records only the checks that passed. If the plan could not be built, omit its digest and record that it was not built; report unreached checks as `not-run`, include only resolved bindings, omit an incomplete context digest, and leave target records empty if no replay was reached. Never invent a digest for an unresolved artifact or claim an unbuilt plan ran.
  - A committed failed `gate` event supersedes any earlier pass; failure to publish the event is an operation error, not a committed verdict. Publication of hidden evidence follows the hidden publication rules (Section 6.5).
- **Gate freshness:** Derive unit status per [State and Trust](state-and-trust.md). A passing gate remains current only while its report and evidence resolve by digest, its `inputs_digest` and the other bindings of Section 4.1 match the current ones, selection and policy included, the session's manifest snapshot has not been replaced since the gate, and the baseline publications and contract approval it used remain current and trusted. A passing gate's own `revealed_digest` does not stale that gate; any subsequent baseline publication, snapshot replacement, or later revealed batch invalidates it. Revalidate against the attempt's stored plan rather than resampling at status time. Any intervening baseline publication invalidates the gate, even if the bytes are identical. Diagnostic comparisons never publish a verdict.
- **Unchanged-input reuse and `--again`:** When nothing bound has changed since the latest trusted `gate` event for the unit — same gate environment and verification mode, `target_revision` recorded on that gate and unchanged, no newer trusted `reproduce` event, and no staleness reason — the gate returns the last answer without running again or writing a new `gate` event. When bound inputs, environment, or verification mode changed, the gate runs normally in every decision mode without setting `forced`.
  - Passing `--again` when nothing bound changed forces a new gate run with `forced: true` on both the `gate` event and `evidence:1` report: allowed for a local interactive user in every decision mode, and on the agent channel under `auto` and `skip`.
  - On the agent channel under `ask`, `--again` with unchanged inputs is refused: the kernel returns the last answer without running the gate and appends a signed `rerun-refused` event (`{unit, at, mode: "ask"}`) to `.ata/log.jsonl` so the report lists the request.
  - Gate summaries count total trusted gate runs, forced (`--again`) runs, and refused rerun requests in the trusted history suffix.
- **Final-check presentation (`ata --final`):** When the final check runs through `ata --final`, it invokes the same authoritative gate operation without altering kernel rules and presents:
  - The independence facts: one status for each check, and what ATA did not check (Section 6.6),
  - Input origin breakdown (`start`, `added`, `revealed`, `sealed`, `new_requirement`),
  - Total trusted run counts, forced (`--again`) run counts, and refused `--again` requests (`rerun-refused`),
  - Sorted distinct `pass_env` variable names configured on the manifest driver (never their values),
  - Any non-default `memory_mb` limit configured on the manifest driver (including `0` when disabled),
  - What was added to this project: the generators saved with `ata add` (each surfaced with `{command, digest}`), and the checkers and drivers that the manifest binds as files. An agent may have written them. ATA cannot know who did, so the report says "added to this project" and names no author,
  - What the tool-use log holds ([State and Trust](state-and-trust.md) §1): how often each command ran, and what came after a failed check. The report calls it a working record that is not protected,
  - Unaccepted differences and incomplete outcomes grouped by cause across the visible and revealed sealed arms — including crash `stderr` grouping when both sides exited non-zero and `stderr` differed, suggesting the way out of proposing to ignore `stderr` (`ata propose <unit> --ignore-stderr --reason "..."`),
  - Accepted differences grouped by location, category, rule ID, and `accepted_by` across the visible and revealed sealed arms (never hidden),
  - The fields checked by type only (`match-type` rules) across the visible and revealed sealed arms, listed also when their values were equal,
  - ATA-derived coverage ("what was never tried", from visible recorded and revealed inputs, vary marks, copy-scan `too-small` files, and sealed inputs that were unavailable or not exhausted),
  - Explicitly `fixed` positions, listed honestly as the caller's choice so locked positions are not mistaken for varied coverage,
  - Three end states: `done` (passed), `fix` (a failure or mismatch is left that the agent can act on, with a concrete next step), and `waiting-for-decision` (only undecided proposals keep the gate from passing).
  It never exposes hidden points, hidden accepted-difference details, or unused sealed inputs.
- **Status (`ata`):** Without a command, `ata` says where the work stands. It runs no program, makes no input and changes no migration state. It answers as on the agent channel ([State and Trust](state-and-trust.md) §8), also when a person asks.
  - **Nothing set up:** without a session it says so and names `ata start` with an example.
  - **Checkers:** it lists each checker that the session target declares with its name, version and digest ([Protocol](protocol.md) §5.3), which a gate policy needs.
  - **For each unit** it says:
    - what is broken or out of date,
    - whether `ata --final` ran, and the independence facts of the last run in one line, with what ATA did not check,
    - how many inputs there are, and in short what no input ever tried,
    - the saved generators and the `note` of the manifest ([Protocol](protocol.md) §2.1),
    - the result of the last `ata diff`, marked as a working result. It comes from an unsigned file and proves nothing. When `hidden_count` is above zero it shows only counts, because an input of that result may be hidden by now,
    - what waits for a decision, and what a decision mode accepted (Section 4.5).
  - **State:** `done`, `fix` and `waiting-for-decision` mean the same as for `ata --final`, and only a gate that is still current gives them. Without a gate, or with a stale one, the state is `not-checked`, and the answer names the next command: `ata diff` while the target is being written, then `ata --final`. So a stale gate never reads as `done`.
  - **Output:** the exit code is `0` whenever the status could be read, whatever it says, and `2` for an error. `--json` prints one object.

### 4.5 Reporting Decisions (ADR-034)

Every gate report, of a failed or preflight-failed attempt too, has a `decisions` member. `status` returns the same member for each unit, without `differences`, as of now. Both have the same form in every decision mode ([State and Trust](state-and-trust.md) §6.4):

| Member | Content |
| --- | --- |
| `mode` | The decision mode in force. |
| `mode_changes` | Every trusted `mode` event in log order, as `{at, mode}`. |
| `recovered` | The reason of the `recover` event that starts the trusted history. Omitted without one. |
| `accepted` | Every accepted proposal of the unit in the trusted history, in log order: `{proposal, action, accepted_by, at, reason, changes}`, with `accepted_by` one of `user`, `auto` and `skip`. |
| `undecided` | Every current undecided proposal of the unit, in log order: `{proposal, action, reason, changes, rejected_before}`. `rejected_before` is the id of the proposal of the unit that the user rejected last, which is why no mode accepts this one ([State and Trust](state-and-trust.md) §6.4). Omitted when there is none. The replies to a proposal and to `record` have the same member. |
| `differences` | Gate only: how many outcomes over all arms list accepted differences (Section 3.7), by `accepted_by`. Only counts above zero. Omitted when nothing was compared. |

- **`changes`** says in one line each what a proposal changes in the state it replaces, manifest defaults included:
  - `set-contract`: every rule added, changed or removed, with its category and path, and whether it covers one input or every input; every relaxed or restored comparison setting; every new or dropped requirement, with its `scenario_id` as long as the active baseline does not hold that input.
  - `set-policy`: every setting that changes, with its old and new value, and whether that weakens the policy. Checks are compared as the gate runs them, the manifest's default checks included. A default that the policy drops or narrows is `weakened:`, also when that shows only in strict mode.
  - `remove-inputs`: every removed `scenario_id` once the removal is accepted. While it is undecided, only how many inputs it removes.
  - `re-record`: no `changes`. The kernel wrote the `reason`, which says it ([State and Trust](state-and-trust.md) §5.1).
- **Nothing drops out:** `accepted` only grows. Turning the mode back, a later revision, adding a removed input again, or restoring a policy removes no entry. When a stored document cannot be read, the entry stays and says that its changes are unknown.
- **Before the verdict:** Every summary of a gate for people names the mode and lists what was accepted without the user before it gives the verdict, and then what waits for a decision. `ata` alone is ordered differently: it gives the state and the next step first and lists those acceptances with each unit, and its line on the last final check says how many differences were accepted and by whom. When differences were accepted, the verdict says how many and by whom, and never only that the gate passed. For example: "Passed. 2 differences were accepted by the agent's decision."
- **Nothing hidden shows:** `decisions` never says whether an input is or was hidden, and quotes no recorded result. The public report and agent-facing views contain it, so a line names a `scenario_id` only when the input cannot be hidden: an input that is only a requirement is not recorded, and a removed input no longer counts. A former requirement that was recorded since may be hidden, so its line says `one input`. The line of a rule that selects one input says only `in one input`. An agent-facing view leaves the hidden arm out of `differences` (Section 6.5). The full detail is in the review of each proposal, for the user.

---

### 4.6 Comparing During Work (`ata diff`)

`ata diff` compares the new program with the old one while the new one is being written. It is a diagnostic: it runs no sealed input, records no gate and can never make a unit `verified`. It answers as on the agent channel, and of the recorded inputs it uses only those that `agent_inputs` returns (Section 5). It never sends a hidden input to the target. While the hidden partition is not drawn yet, nothing runs, and it says to run `ata --final` first. Its last result is kept as a working record ([State and Trust](state-and-trust.md) §1).

- **Migration set up from two commands** (`--old`, `--new`): ATA knows both programs, so it also runs inputs that are given or made with the unified `multiply` input maker (shared with `ata --final`: CLI auto-vary with optional `fixed` / `vary` marks, structure-aware HTTP mutation, saved generators run with `ATA_SEED=0`, and `--extra`), applies `--read-with` and `--ignore-*`, and shrinks what shows a difference. When a saved `--ignore-file` or `--read-with` matches a new file, it proposes the matching `set-contract` change, which a decision mode that covers it accepts at once; it changes no other migration state.
- **Migration with a hand-written manifest:** the kernel compares the target with the recording on the visible recorded inputs (the agent comparison of `compare`, under the rules of Section 3), and the differences are grouped by cause as by `ata --final` (Section 4.4). It also runs the baseline-free scenarios of an approved contract (`new_requirement_scenarios`) that are not in the hidden partition. It changes no migration state. Everything in the item above needs the two commands, so each is refused with one sentence, and so are `--timeout-seconds`, `--memory-mb`, and `--jobs`. Saving a generator with `ata add "<cmd>" --as generator [--part UNIT]` **is** allowed on hand-written manifests so `ata --final` runs it (Section 4.2), while `ata diff` itself only compares against the recording.

### 4.7 Capturing Inputs (`ata add --record`)

`ata add --record [--part UNIT] [--out FILE] [--sequence] [--upstream URL] [--port PORT] [-- <cmd...>]` captures re-executable scenario inputs from external traffic or subprocess runs and either writes them to JSONL for inspection (`--out FILE`, or `-` for stdout) or feeds them directly into `add_inputs` (Section 5). Because it is a local CLI helper under `ata add`, no new top-level command is added and `ata-mcp` does not expose `--record`. Recorded inputs still go through the normal double-run on the original with no approval required, so baselines remain `reproduced` (never `observed`, Section 2.1).

- **Two modes:**
  - **One-shot (`-- <cmd...>`):** spawns `<cmd...>` for end-to-end or subprocess test runs, exporting `ATA_RECORD_URL` in HTTP mode or `ATA_RECORD_CMD` in CLI mode. In CLI mode, it also prepends a safe single-executable `PATH` basename shim only when the original command is a single executable whose basename does not collide with `<cmd>`.
  - **Live (no `-- <cmd...>`):** runs the local loopback HTTP reverse proxy or CLI shim until Enter or stdin EOF, flushing incrementally when `--out FILE` names a file path, for manual `curl`/browser traffic or interactive CLI runs.
- **HTTP mode** (`http-sequence` migration or `--upstream URL`): runs a local loopback HTTP/1.1 reverse proxy (launching the original app from manifest slots when `--upstream` is omitted). It strips transport and noise headers (such as `host`, `content-length`, `connection`, `transfer-encoding`, `keep-alive`, `accept-encoding`, and `user-agent`), encodes JSON request bodies as canonical ADR-015 values, and encodes binary or non-JSON bodies as `$bytes`. By default, each request becomes its own deduplicated `scenario:0` input; `--sequence` combines all captured requests into one multi-step `http-sequence` scenario with per-step observation points (plus `files` and `changed_files` on the final step when declared).
- **CLI mode** (generated `--old`/`--new` migration): exposes a thin cross-platform shim invoking the internal hidden `ata _record-exec` helper, forwarding arguments, stdin (up to 4 MiB, encoded as a UTF-8 string or `$bytes`), and added or modified environment variables to the old program while appending JSONL input lines safely.
- **Deduplication and ingestion:** captured inputs are deduplicated by canonical `scenario_id` in first-seen order. `--out FILE` writes the deduplicated JSONL without modifying migration state; otherwise, `ata add --record` feeds the captured inputs directly into `add_inputs`.
- **Scope boundary:** capture covers external or spawned calls and live traffic only. In-process test suites (`supertest`, `TestClient`, `pytest`, `httptest`) are not intercepted; read those tests and feed the resulting inputs via `ata add inputs.jsonl`.

---

## 5. One Kernel API (ADR-022)

One kernel API owns migration state, comparisons, and the verification gate, regardless of caller (CLI, MCP server, or custom workflows). All clients share the same validation and publication rules; only the local user decision channel holds decision authority.

| Operation | Core Semantics |
| --- | --- |
| `init`, `discover` | Enroll a checkout and start its session; record the units the manifest reports. |
| `agent_inputs` | List the recorded and revealed inputs of a unit that an agent may see: none of the hidden partition, no unspent sealed scenario, and nothing at all while hidden inputs are not drawn yet. Runs nothing. `ata inputs` prints them (Section 6.5). |
| `record`, `baseline` | Publish or read original evidence as an immutable baseline set keyed by `(scenario_id, point)` (not a single trace or positional cases). A baseline reference identifies the immutable set, not its approval status. Recording a unit that already has a baseline publishes nothing, extends the baseline, or stages a `re-record` proposal ([State and Trust](state-and-trust.md) §5.1). |
| `add_inputs` | Add the inputs in the request to one or more units (including inputs captured via CLI-only `ata add --record`, Section 4.7): record only the new ones on the original and extend each baseline ([State and Trust](state-and-trust.md) §5.3). Needs no user decision and is available to every client. It refuses anything that is not an addition instead of staging a proposal. |
| `propose_removal` | Submit a `remove-inputs` proposal with a reason ([State and Trust](state-and-trust.md) §5.4). The inputs count until the user approves, and no command waits for the decision. |
| `reproduce` | Re-execute baseline reproduction on the original side, compute precomputed whitespace-normalized copy-scan fingerprints over `original_files` (stored under `.ata/objects/<fingerprints_digest>` without raw original source text), and append a signed `reproduce` event binding `(unit, baseline_digest, original_revision, fingerprints_digest?, original_observations_digest, at)`. Once the baseline is reproduced, it also makes and stores the sealed batches for a gate without the original, by the rules of Section 4.2, and reuses what is stored. It always uses the minimum of `--strict` (Section 6.1), because it cannot know the mode of the later gate. When too few inputs are left for a batch because a limit was reached, or none was kept, it fails with that reason and appends no event. When nothing can be varied, or all possible inputs were tried before, it succeeds, stores no input and says so. Its reply never says how many inputs are stored. |
| `propose_contract`, `propose_policy` | Submit a candidate migration contract (`set-contract`) or gate policy (`set-policy`) and review reason for a unit. The kernel validates the candidate and binds the current `prior_contract_digest` or `prior_policy_digest` and exact candidate digest to the stored proposal. |
| `proposal`, `decide` | Retrieve a proposal and its digest for review; `approve` or `reject` that exact proposal through the local user decision channel only. Only a trusted, current approval activates the candidate. MCP and custom workflows may propose, never decide. |
| `would_accept` | List the waiting proposals that `set_mode` would accept for a mode, in order, without changing anything. Both use the same selection. Through the local user decision channel only. |
| `set_mode` | Set the project's decision mode and accept the waiting proposals it covers, through the local user decision channel only ([State and Trust](state-and-trust.md) §6.4). Returns those approvals. MCP and custom workflows cannot set it. |
| `compare`, `gate` | Return or address a point-keyed comparison (one evidence arm) broken down by contract category (`preserve`, `may-differ`, `match-type`, `excluded`, `must-change`, `new-requirement`). `gate` evaluates the built-in checks and any evidence items the policy requires, makes and runs sealed scenarios for every caller (Section 4.2), returns the last answer without re-running when nothing bound changed (unless `--again` forces a run with `forced: true`, or appends `rerun-refused` on the agent channel under `ask`; Section 4.4), and is the sole path that publishes a trusted verdict; `compare` is diagnostic and never a gate; on the agent channel it does not send hidden inputs to the target, and runs nothing while the hidden partition is not drawn. |
| `status` | Return derived unit status (`discovered`, `recorded`, `verified`, `not-supported`), unit `source`, reasons, and `decisions` (Section 4.5), never an independent client verdict. Clients may also read the answer of the latest trusted gate and why it is stale, without running a gate. |
| `recover` | Start a new trusted history suffix after lost authority, through the local user decision channel only. The manifest snapshot from before it runs only after the user has confirmed it ([State and Trust](state-and-trust.md) §4). MCP and custom workflows cannot recover. |
| `snapshot` | Replace the session's kernel-owned manifest snapshot in `.ata/objects/` and append a signed `snapshot` event, through the local user decision channel only. MCP and custom workflows cannot replace snapshots. |

**Shared API invariants:**
- No operation waits for a decision, and an undecided proposal stops none, for any client. The one input that such a proposal keeps from being recorded is a new requirement that it declares ([State and Trust](state-and-trust.md) §5.3). When a decision mode accepts a proposal at once, the reply carries that `decision`; `record` names the replacement it published as `proposal`.
- One-point and multi-point scenarios share the exact same observation keys and report structure.
- Reports keep baseline, expectation, and target observations strictly separate.
- Missing observations, unrun observation points, and execution failures are never reported as behavior mismatches; an `excluded` exclusion is never a verified match.
- There are no case-level waivers: all approved exceptions belong to the migration contract.
- API views return only artifact references and projections permitted by hidden publication policy.
- This defines operational semantics rather than a frozen wire schema or error-precedence table for operations outside the core verification slice; it does not prescribe runner–driver execution or manifest commands.

---

## 6. Gate Policy, Evidence Items, and Independence (ADR-029, ADR-030, ADR-031)

### 6.1 Gate Policy Document and Approval (`set-policy`)

- A gate policy document (`urn:ata-protocol:schema:policy:1`) declares:
  - `schema`: `"urn:ata-protocol:schema:policy:1"`
  - `unit`: opaque unit ID; must equal the proposal unit and, at gate time, the gated unit.
  - `revision`: positive integer (`>= 1`).
  - Optional `hidden_count`: non-negative integer count of scenarios to hide from the eligible scenarios of `B0` (Section 6.2; defaults to `0` when omitted or when no policy is active).
  - Optional `sealed`: object with required non-negative integer `batch_size` (and optional `x-` extensions):
    - `batch_size: 0` explicitly disables Phase 2 for the unit, in every mode.
    - `batch_size >= 1` is the minimum number of sealed scenarios for each batch (Section 4.2), instead of `30`. The gate also fails when nothing can be varied (and no generator is registered), or when a gate without the original finds nothing stored, unless all possible inputs were tried before (Section 4.2).
    - When `sealed` is omitted (or no approved policy is active), the minimum is `30`, or the manifest default when that is higher.
  - Optional `environment`: `"local"` or `"separate"`. When set to `"separate"`, the gate requires `--env separate` and fails if invoked under `--env local`.
  - Optional `copy_scan`: object with optional `ignore` array of portable relative path strings (explicit user-approved ignore entries for shared boilerplate or verbatim constants) and optional `x-` extensions.
  - Optional `checks`: map of required external checks keyed by check IDs in shared name syntax (`^[a-z0-9][a-z0-9._-]*$`).
  - Optional `x-` opaque extension metadata members.
- **Precedence and manifest defaults:** Effective gate configuration resolves in order: **approved per-unit `contract:1` / `policy:1` > session manifest defaults pinned at `ata start` (combination `targets.<R>.sources.<S>` over target `targets.<R>`) > kernel built-in fallbacks** (`hidden_count: 0`, a minimum of `30` sealed scenarios per batch, `copy_scan.enabled: true`, no checkers, and all-exact comparison). At `ata start`, the host activates non-optional `targets.<R>.checkers` (`optional: false`, `kind` defaulting to `x-<name>`, `scenarios` defaulting to `"selection"`, `bound` defaulting to declared `inputs` plus `"target-artifact"`) and manifest-declarable policy defaults (`hidden_count`, `sealed.{batch_size, strict_batch_size}`, `copy_scan.{enabled, ignore}`), locked by the session's manifest snapshot and printed transparently with no interactive prompt. A manifest default for `sealed.batch_size` can only raise the minimum above `30`; a lower one has no effect. The exception is `0`, which turns Phase 2 off in `default` mode.
- **How many sealed scenarios:** A batch grows beyond its minimum, up to `200` inputs, while a budget of 30 seconds lasts. All units of one check share this budget, and only making inputs counts towards it. The minimum does not depend on it, and a minimum above `200` still holds. ATA stops making one batch after 5 minutes, or after 10 tried inputs for each one needed. These numbers are starting values of the reference host and will be adjusted once measured. The user and the agent have no option for them other than the policy and `--strict`.
- **Verification modes (`default` vs `--strict`):** the final check has two verification modes — `default` (ordinary runs) and `--strict` (`ata --final --strict`; canonical flag, no alias) — plus a display-only `--verbose` flag that never changes verification semantics:
  - In `default` mode, non-optional manifest checkers and approved `policy:1` checks run, and Phase 2 uses the effective minimum per batch.
  - In `--strict` mode, the gate additionally runs `optional: true` checkers declared on the session target and doubles the minimum per batch, or uses `sealed.strict_batch_size` when that is higher. A manifest default of `batch_size: 0` counts as none here, so the minimum is then at least `60`; an approved `0` stays off. `reproduce` always uses this minimum. `--strict` never weakens an approved `policy:1` (for example, it never reduces a higher approved `batch_size`, drops approved checks, or relaxes `environment: "separate"`).
  - Gate reports (`evidence:1`) record optional `mode` (`"default"` or `"strict"`) and `defaults` (`{contract, policy, checkers}`) provenance.
- Gate policy adoption (`set-policy`) follows the same local decision authority and lifecycle rules as migration contracts ([State and Trust](state-and-trust.md)):
  - Any caller may submit `propose_policy`, which validates the candidate policy, binds `prior_policy_digest` (`null` on first adoption) and `policy_digest`, and stores the proposal. Every subsequent revision must increment the active policy `revision` by `1`.
  - Only a trusted `approve`, by the user or under the decision mode `skip`, activates the candidate policy.
  - Any change to the active policy invalidates prior gate verdicts. When no approved policy is active and the manifest declares no policy defaults or checkers, the kernel evaluates with `hidden_count: 0`, the default minimum of `30` sealed scenarios per batch, and no configured checks.

### 6.2 Hidden Partition and Independence Reporting

- If the gate policy requires a hidden subset, the kernel samples `hidden_count` scenarios uniformly without replacement strictly from the distinct eligible `scenario_id`s, using a kernel-private random seed. The remaining selected scenarios (plus any previously revealed sealed batches) constitute the Phase 1 visible arm.
- **Eligible scenarios:** the scenarios of the root of `B0` ([State and Trust](state-and-trust.md) §5.3) that are still in `B0`, except any that a trusted addition to the unit recorded as a new input, a first one with `extends: null` included, or a trusted gate of the unit revealed. The exception matters after an approved replacement, whose new root can contain such scenarios. Added inputs and revealed batches are therefore always visible, even when they were added before the first draw. A unit without a baseline has no eligible scenario.
- Fix the partition once per binding of unit, active policy digest, active contract digest (or its absence), `hidden_count` in effect, root of `B0` (or its absence), and the set of eligible `scenario_id`s. Persist it in kernel-private storage (Section 6.5) and reuse it for every later gate and agent-facing view under the same binding.
- **Hidden scenarios stay hidden:** Only a change to one of those bound inputs changes the partition, and each such change needs an approval or the user: a policy or contract, a removal of an eligible input, a replacement of the baseline, or a manifest snapshot with another default `hidden_count`. The kernel then keeps every scenario that the unit's last partition hid and that is still eligible. When `hidden_count` asks for more, it draws the missing ones at random; when it asks for fewer, it draws at random which ones to keep. So a hidden scenario becomes visible to the agent only through a policy with a lower `hidden_count`, or when it is removed and then added again; the report lists both (Section 4.5). A fresh draw for each change would be unsafe, because under a decision mode an agent can change the contract, and under `skip` the policy and the baseline, as often as it wants, and would see every scenario in turn.
- An addition changes none of those inputs. Neither does a repeated gate, a failed or aborted attempt, a hidden failure, or a revealed sealed batch, so neither repeated gating nor repeated adding can reveal a different visible complement each time. A persisted partition that cannot be read or validated is a state error, never a reason to draw again.
- An unsatisfiable partition fails the gate, and the reason names the required and the eligible count. Added inputs do not count toward `hidden_count`, and the kernel never hides fewer scenarios than required. A unit whose first recording held fewer inputs than `hidden_count`, for example because it started without any, needs an approved policy with a lower count.
- The hidden share of the selection shrinks as inputs are added. An added input can also behave like a hidden one under another `scenario_id`, and its result is visible. The partition hides which recorded scenarios the gate withholds, not what the target does on similar inputs; sealed scenarios are the main protection against fitting to visible inputs.
- All observation points of a scenario belong to the same arm.
- Commit the digest of the canonical array of sorted distinct hidden `scenario_id`s before target replay begins. Producer seeds are provenance only, never partition seeds.
- Report the independence layers actually used in `independence` (`urn:ata-protocol:schema:evidence:1`):
  - Optional `hidden`: `{commitment_digest, status}` (`"used"` or `"not-run"`), present when a static hidden partition applies.
  - Required `sealed`: `{status, batch_size, batches?, reason?, revealed_digest?}`, where `status` is `"pass"`, `"fail"`, `"not-run"`, or `"unavailable"`, `batch_size` is the number of sealed scenarios run in Phase 2 over all batches, and `revealed_digest` addresses the published `revealed-batch:0` object when sealed scenarios were revealed.
  - `sealed.batches` lists every batch as `{made_from, count, failed, changing, exhausted}`. It is omitted when nothing was made or stored. The same `made_from` can appear more than once (Section 4.2).
    - `made_from`: `"start"` for the inputs the unit started with, `"added"` for inputs added later, `"generator"` for inputs made by a saved generator (Section 4.2).
    - `count`: how many inputs of the batch ran.
    - `failed`: how many were dropped because the original failed on them or answered incompletely.
    - `changing`: how many were dropped because the two runs on the original differed.
    - `exhausted`: `true` when no more different inputs existed.
  - Required `execution_isolation`: `{method: "temp-dir" | "separate" | "none", original_absent_checked: boolean}`.
  - `copy_scan`, in every new report, with `not-run` when no scan ran (the schema keeps it optional, so that older evidence stays readable): `{status: "pass" | "fail" | "not-run" | "not-applicable", fingerprints_digest?, reason?, matches?, too_small_files?}`, where each entry in `matches` is `{target_path, original_path, snippet, kind: "contiguous" | "windows"}` and `too_small_files` lists original paths shorter than the scan threshold.
- **Copy scan rules (ADR-031):**
  - Precomputed whitespace-normalized chunk fingerprints over `original_files` are stored in `.ata/objects/<fingerprints_digest>` (never storing raw original source text), allowing `--env separate` to scan without original source files on disk.
  - Scans target workspace text files (skipping paths listed in user-approved `policy.copy_scan.ignore`) and UTF-8 / printable byte runs extracted from `prepared.*` and `target-artifact` binary artifacts.
  - Flags a match when a target file or binary byte run contains either a contiguous whitespace-normalized match of at least 200 characters (`kind: "contiguous"`) or at least 3 non-overlapping 64-character whitespace-normalized windows from the same original file (`kind: "windows"`). Each match reports the matched target path, original path, match kind/location, and matched snippet.
  - Original files shorter than the scan threshold are reported honestly in `too_small_files` (as `too-small`). When `original_files` is omitted or empty, or when every original file is `too-small` so no file is scannable, `copy_scan.status` is `"not-applicable"` — never silently `"pass"`.
- A gate cannot pass without all layers required by policy.

### 6.3 Evidence Items and Configured Checks

- Gate input is a list of evidence items (`urn:ata-protocol:schema:evidence:1`), each carrying:
  - `kind`, `claim` (descriptive, never executable policy), `scenarios_digest` (addressing the canonical array of sorted distinct `scenario_id`s covered by the claim), `checker`, `bound`, and `status`,
  - Plus `check` on every item produced by an externally invoked checker.
- Resolve the scenarios that `scenarios_digest` covers, the checker's pinned `{name, version, digest}` identity ([Protocol](protocol.md)), and every applicable input binding. A stale or invalid item cannot satisfy a check.
- The gate policy's `checks` map uses check IDs in shared name syntax (`^[a-z0-9][a-z0-9._-]*$`) as keys. Each check entry specifies:
  - `kind`
  - `checker`: `{name, digest}`, the key under the session target's `checkers` and the identity digest the user approves. The identity covers the checker's declared configuration ([Protocol](protocol.md)), so editing its command, slots, inputs or files changes the digest. When the target declares another digest for `name`, the host does not invoke the checker and the check fails; using a changed checker requires a new policy revision. The declared `version` is part of the digested entry and is carried in the evidence item's `checker` identity, but the policy pins `{name, digest}` only: a version change is a digest change.
  - `scenarios`: either `"selection"` (the entire Phase 1 frozen selection) or an explicit `scenario_id` set pinned in the policy before partitioning. It must not be derived from arm membership, so the IDs sent to the checker never reveal the hidden complement.
  - `bound`: binding names ([Protocol](protocol.md)).
- The host invokes each configured check once, stamps the resulting item's `check` field with its check ID, and records the result for that invocation.
- Only that stamped item can satisfy a required check: it must be a single valid `pass` item matching that check ID, `kind`, pinned `checker` identity, `scenarios_digest`, and `bound` inputs. A result from a different check or conflicting results cannot satisfy it; submitted items without `check` add claims only.
- Items that cover hidden scenarios follow the hidden publication rules in Section 6.5.
- Report `pass`, `fail`, or `not-run` for configured checks. A gate that stops early reports each configured check that did not run as `not-run`; only a stop before the contract, policy and manifest checkers are resolved names none, because the checks are not known yet. A check whose checker the target declares under another digest is `not-run`, and its item names the declared identity. A check whose checker the target does not declare at all has no `checker` identity, so it has no item; the gate reason names it.
- Official checker and evidence `kind` values are `"differential"`, `"independence"`, and experimental `"x-*"`. `"differential"` denotes baseline comparison under the approved contract; an external claim of kind `"differential"` never substitutes for the kernel's own built-in comparison. `"independence"` denotes checks that verify the target does not invoke or depend on the original implementation (reported in the independence report's `checkers` row, Section 6.6). Experimental `"x-*"` kinds add claims only, never comparison semantics or authority.

### 6.4 Invoking a Configured Check

- Invoke each check required by policy once using its pinned command and the one-shot operation command framing ([Protocol](protocol.md)).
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

### 6.5 Hidden Publication and Sealed Storage

- Keep the full report, frozen plan, and any revealing artifacts kernel-private while hidden evidence stays unpublished by policy.
- Persist hidden artifacts and unspent sealed scenarios only in plain kernel-private external storage outside `.ata/` (inside the local authority directory, portable via `--authority` / `ATA_AUTHORITY_DIR`), never under `.ata/objects/` or addressed from `.ata/log.jsonl`.
- Sealed scenarios are made from secret operating-system randomness. A revealed one carries `seed: null`, since a published seed would let an agent compute unspent ones. A scenario from a saved generator also records `{name: "generator.<short>", version: "custom", digest}` in its `provenance`, where `digest` is the `sha256:` content digest over the canonical JSON of the command words and every project-local file referenced by the command (Section 4.2), bound via `revealed-batch:0` / `revealed_digest`.
- Stored batches are keyed by `(enrollment, unit, root)`, where `root` is the root of the active baseline ([State and Trust](state-and-trust.md) §5.3), and never exposed to agent-facing views. Each keeps its `made_from` and the `baseline_digest` it was made for. The reply to an addition never says that an input equals a hidden or an unspent sealed scenario.
- The order of writing makes a crash harmless at any point, so stored inputs are neither lost nor replaced by others:
  1. The kernel stores new batches before the target runs any of them.
  2. It publishes the entries that ran as an immutable `urn:ata-protocol:schema:revealed-batch:0` object under `.ata/objects/`, and commits the `gate` event whose `revealed_digest` addresses it.
  3. It removes the stored batches only then. If it stops before that, a reader treats every stored entry that a trusted `gate` event already revealed as gone.
- The public report exposes only counts, the hidden commitment digest, and reached or `not-run` status for the hidden arm, with non-revealing reasons if needed.
- Never expose hidden `scenario_id`s, point-level details, or object addresses that allow a caller to resolve hidden items through another view. An agent-facing view may omit even counts and show only a general hidden failure. When its `decisions` leave out the hidden arm, it says that hidden results are not counted.
- An agent-facing diagnostic view hides the partition persisted for the current binding; while no partition has been drawn for that binding, it shows no point.
- **Visible inputs (`ata inputs [UNIT]`):** lists the recorded inputs that `agent_inputs` returns (Section 5), each with its full `scenario_id`, which `ata remove-inputs` needs, and its vary marks. It runs nothing and answers as on the agent channel, also when a person asks. While the hidden partition is not drawn yet, it says that inputs are withheld for that reason, and gives no number that would show how many. The exit code is `0`, or `2` for an error. `--json` prints the same list.
- **Hidden results for the user (`ata --show-hidden [UNIT]`):** shows the hidden inputs of the unit's last gate and their results, from the kernel-private report of that gate. It runs nothing and changes nothing.
  - Only the user may ask. It needs a terminal on stdin, stdout and stderr, and refuses `--json`. So the answer does not end up in a file or in output that an agent reads.
  - It never shows an unused sealed input, how many are stored, or that there are any.
  - It says so when no gate ran, when the gate is stale, when nothing is hidden, and when the private report is not on this machine.
- An early abort does not release the hidden set.
- A public scenario body or baseline can be used to test hidden membership, not secret inputs. If policy requires secret inputs, select only eligible inputs that have not been disclosed, and withhold revealing baseline, contract, and proposal artifacts as well as gate and status details.

### 6.6 Independence Report (ADR-031)

- **Facts, not a verdict:** ATA cannot prove that a target works without the original, so no report claims it. After the decisions (Section 4.5), every gate summary gives:
  1. `outputs match: N/N`: the exact behavioral match count over evaluated points across arms.
  2. One status for each of four checks, with its reason.
  3. What ATA did not check.
  There is no overall answer and no grade.
- **Form:** `independence` in the answer of a gate is `{checks, not_checked}`. It is derived from the `evidence:1` report and is not a part of it.
  - `checks` always has four entries `{check, status, reason, evidence?}`, in the order of the table below. `status` is `pass`, `fail`, `not-run` or `not-applicable` (the check did not apply, never that it was skipped). `reason` is one line of plain words and always there. `evidence` lists each finding of a failed check.
  - `not_checked` is always exactly `ATA did not check whether the program reaches the original another way.` It is there also when every check passed.

  | `check` | Status, first match wins |
  | --- | --- |
  | `original-left-out` | `fail` when a path of `original_files` was present under `--env separate`. `not-run` when `execution_isolation.method` is `"none"`. `pass` when `original_absent_checked` is `true`. Otherwise `not-applicable`, because the manifest names no `original_files`. |
  | `copied-source` | The status of `copy_scan`, or `not-run` when the report has none. |
  | `secret-inputs` | `pass` or `fail` as in `sealed.status`. Otherwise `not-run`: sealed inputs were turned off, unavailable or not reached. Reports for people call sealed inputs secret inputs. |
  | `checkers` | Only checkers of kind `independence` count: `fail` when one failed, `not-run` when one gave no result, `pass` when there is at least one. Without a result of this kind: `not-run` when the gate failed and `defaults.checkers` is not `"none"`, since the gate may have stopped before one ran, and otherwise `not-applicable`. |

- **No effect on the gate:** these statuses only describe. What makes a gate pass or fail is in Sections 4.2, 4.3, 6.2 and 6.3.
- **What stays open:** a target that starts the original by its absolute path can pass all four checks. That is why `not_checked` never goes away.
- **Manifest without a snapshot:** `--no-snapshot` changes no status. The report names the manifest as unpinned next to the checks, because its files could have changed between two runs.
- **On the agent channel,** the reason of `secret-inputs` never says how many inputs were dropped.
- **Concrete reported layers:** Next to these facts, gate summaries expose what they rest on, from the unit's latest trusted gate and trusted history suffix, while obeying hidden publication rules (Section 6.5):
  - Output agreement per arm (visible, hidden counts only per Section 6.5, and sealed),
  - Sealed scenario result (`status`, `batch_size`, `batches`),
  - Execution environment (`execution_isolation.method`: `"separate"` vs. `"temp-dir"` vs. `"none"`, and `original_absent_checked`),
  - Copy-scan status (`pass`, `fail`, `not-run`, `not-applicable`, and `too_small_files`),
  - Configured checker results grouped by kind (including `independence`),
  - Comparison settings in force (`key_order`, `messages`, `error_native`, their source, active contract exceptions, and how many errors were checked by kind only),
  - Staleness (whether the latest gate still binds current inputs, baseline, contract, and policy, and explicit staleness reasons),
  - The `decisions` of that gate (Section 4.5),
  - Gate run counts in the trusted history suffix: total trusted gate runs, forced (`--again`) runs, and timestamps of refused rerun requests (`rerun-refused`).
- **Where they are shown:** `ata --final` shows all of this together with the rest of its report, and `ata` shows the four facts and `not_checked` in one line (Section 4.4).
