> **Status: Proposed (not yet accepted)**
>
> This document preserves ADR-029 (`029-gate-policy-and-held-out.md`), which has **not** yet been exercised by a kernel prototype or accepted as normative ATA standard text. Do not treat its requirements as active until an ADR accepts them.

# Gate Policy, Evidence Items, and Held-Out Partition (Proposal)

- **Status:** Proposed
- **Source ADR:** ADR-029

## 1. Context (ADR-029)

ADR-024 makes evidence items the gate input and prevents external checks from overruling the kernel; [Verification](../verification.md) (ADR-021, ADR-026) gives held-out partitioning to the kernel and specifies gate binding, mandatory kernel checks, publication, and freshness. The rules in this proposal were originally drafted alongside ADR-018 and ADR-021 and remain unchanged; they stay `Proposed` until a kernel held-out prototype and a configured external check exercise them.

---

## 2. Held-Out Partition (ADR-029)

- If the gate policy requires a held-out subset, the kernel samples the required number uniformly from the distinct eligible `scenario_id`s without replacement, using a kernel-private random seed. The remaining selected scenarios constitute the visible arm.
- An unsatisfiable partition fails the gate.
- All observation points of a scenario belong to the same arm.
- Commit the digest of the canonical array of sorted distinct held-out `scenario_id`s before port replay begins. Producer seeds are provenance only, never partition seeds.
- Report the independence layers actually used separately from those required by policy ([Verification](../verification.md)):
  - Whether the committed held-out arm was used or `not-run`;
  - Whether cases used were generated at gate time;
  - Which generators actually used are explicitly trusted by policy as independent of port production (none by default);
  - Whether execution isolation was used.
- An archived draw does not count as fresh. Fresh scenarios obey the exact same baseline and contract requirements as any other scenario.
- A gate cannot pass without all layers required by policy.

---

## 3. Evidence Items and Configured Checks (ADR-029)

- Gate input is a list of evidence items (`urn:ata-protocol:schema:evidence:0`), each carrying:
  - `kind`, `claim` (descriptive, never executable policy), `scenarios` (addressing the canonical array of sorted distinct `scenario_id`s covered by the claim), `verifier`, `bound`, and `status`,
  - Plus `check` on every item produced by an externally invoked verifier.
- Resolve the `scenarios` scope, the verifier's pinned `{name, version, digest}` identity ([Tool Protocol](../tool-protocol.md)), and every applicable input binding. A stale or invalid item cannot satisfy a check.
- The gate policy's `checks` map uses check IDs in shared name syntax (`^[a-z0-9][a-z0-9._-]*$`) as keys. Each check entry specifies:
  - `kind`
  - `verifier`: a key under `components.verifiers`
  - `scenarios`: either `"selection"` (the entire frozen selection) or an explicit `scenario_id` set pinned in the policy before partitioning. It must not be derived from arm membership, so the IDs sent to the verifier never reveal the held-out complement.
  - `bound`: binding role keys ([Tool Protocol](../tool-protocol.md)).
- The host invokes each configured check once, stamps the resulting item's `check` field with its check ID, and records the result for that invocation.
- Only that stamped item can satisfy a required check: it must be a single valid `pass` item matching that check ID, `kind`, `verifier` identity, `scenarios` scope, and `bound` inputs. A result from a different check or conflicting results cannot satisfy it; submitted items without `check` add claims only.
- Items whose scope includes withheld scenarios follow the held-out publication rules in Section 5.
- Report `pass`, `fail`, or `not-run` for configured checks.
- Tool-specific evidence uses `x-` kinds and adds claims only, never comparison semantics or authority. `differential` denotes baseline comparison under the approved contract; an external claim of kind `differential` never substitutes for the kernel's own built-in comparison.

---

## 4. Invoking a Configured Check (ADR-029)

- Invoke each check required by policy once using its pinned command and the one-shot operation command framing ([Tool Protocol](../tool-protocol.md)).
- Send on stdin:
  - `schema`: `"urn:ata-protocol:schema:verifier-request:0"`
  - `check`: check ID
  - `kind`: check kind
  - `verifier`: pinned `{name, version, digest}` identity
  - `scenario_ids`: authorized `scenario_id`s in canonical set order (never send arm/partition membership)
  - `bound`: required `bound` digest map
  - `slots` and `bindings`: the verifier's configured slots and resolved bindings
- The reply on stdout is `{"ok":{"claim":"…","status":"pass"}}` or status `"fail"`.
- The host binds that single reply to this invocation's check ID, `kind`, `verifier` identity, scope digest, and input bindings. The invoked program cannot relabel its result; command errors fail the invocation and never satisfy the check.

---

## 5. Held-Out Publication (ADR-029)

- Keep the full report, frozen plan, and any revealing artifacts kernel-private while held-out evidence is withheld by policy.
- Persist withheld held-out artifacts only in kernel-private external storage outside `.ata/`, never under `.ata/objects/` or addressed from `.ata/log.jsonl`.
- The public report exposes only counts, the held-out commitment digest, and reached or `not-run` status for that arm, with non-revealing reasons if needed.
- Never expose withheld `scenario_id`s, point-level details, or object addresses that allow a caller to resolve withheld items through another view. An agent-facing view may omit even counts and show only a general held-out failure.
- An early abort does not release the held-out set.
- A public scenario body or baseline can be used to test withheld membership, not secret inputs. If policy requires secret inputs, select only eligible inputs that have not been disclosed, and withhold revealing baseline, contract, and proposal artifacts as well as gate and status details.

---

## 6. Rationale, Rejected Alternatives, and Consequences (ADR-029)

- **Why:** A partition drawn and committed by the kernel before replay cannot be chosen by whoever produces the port. Binding each check to its exact invocation prevents a verifier from relabeling or reusing a stale result.
- **Rejected alternatives:**
  - *Model held-out as a second migration unit:* a second verdict does not establish that the kernel privately selected a disjoint arm for the original scope.
  - *Publish withheld per-point evidence:* anyone able to read it can train on the held-out set.
- **Consequences:** A hidden subset provides no secrecy against a party that can infer or read its membership.
