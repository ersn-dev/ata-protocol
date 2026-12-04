# ADR-019: Repository state and decision trust

- Status: Proposed
- Date: 2026-12-04

## Context

Migration evidence belongs with the port. Repository access is enough to propose a decision, not
to approve it. A crash between an artifact write and its commit must not publish evidence.

## Decision

Only the kernel writes `.ata/` at the repository root, under the exclusive `.ata/lock`. Commit
its state files, not the lock or temporary recovery files. Initialization writes an ignore file
for these local files. The state is:

- `session.json`: schema `urn:ata-protocol:schema:session:0`, `source` and `target` objects each
  with `plugin` and `role`, a repository-relative slash-separated directory `out` (no parent
  traversal), and `repo_id` (a random 128-bit id encoded as 32 lowercase hex digits).
- `idl.json`: the neutral IDL.
- `traces/<first 32 hex of SHA-256(unit id as UTF-8)>.jsonl`: the current baseline per unit.
- `decisions.jsonl`: append-only proposals and decisions. `propose` has `id` (`d-<positive
  decimal integer>`), `at`, `unit`, `trace_hash`, `action`, and `reason`. `accept` requires
  `case_id` and `observation_digest`; `re-record` forbids both. `approve` and `reject` have
  `proposal`, `proposal_digest`, `at`, and `sig`. `proposal_digest` hashes the canonical full
  proposal event; the first authentic decision for that proposal is final.
- `audit.jsonl`: append-only commit log. `discover` has `at` and `idl_hash`. `record` has `at`
  and `traces`, a nonempty list of `{unit, trace_hash}` with distinct units, committed together.
  `gate` carries the evidence in ADR-021. Every event has an `event` member naming its kind.

Writers use RFC 8785 JSON, UTF-8 with LF after each log event. Times are RFC 3339 UTC. Readers
reject duplicate object members. Digests use `sha256:` followed by 64 lowercase hexadecimal
digits. State shapes are defined by the session, decision and audit schemas (version 0). The
latest commit naming an artifact identifies it by digest. Install artifacts atomically, then
append the audit event as the commit point. An interrupted write must not publish uncommitted
artifacts or hide the previous committed version. Status is computed; there is no `units.json`.

A `sig` is `hmac-sha256:` followed by 64 lowercase hex digits, computed over the UTF-8 canonical
whole event with `sig` removed, excluding any LF. The kernel keeps an independent random 32-octet
key per repository outside the repository at `$XDG_DATA_HOME/ata/keys/<repo_id>` (default XDG
data home when unset). It creates the key on initialization. A copied repository without a local
key can establish its own when next signing. A missing, malformed, foreign-key or otherwise
unverifiable signature conveys no authority; readers may retain such lines to report them. The
user must re-approve on the new machine. Only the user command `ata decide`, after interactive
confirmation, may approve or reject; neither MCP nor the orchestrator may decide. Confirmation
binds the user to the digest of the proposal shown for review. The kernel checks it against the
stored proposal under the repository lock before signing; a changed proposal requires new review.

## Why

Canonical digests relate the reviewed proposal to the exact approval and distinguish committed
artifacts from interrupted writes. A local key separates authority from repository write access.

## Rejected alternatives

- Store statuses: they become stale independently of the files and current revisions.
- Commit the signing key: anyone who could propose could also approve.

## Consequences

Users, the kernel, and installed plugins are trusted. An agent with unrestricted access to the
user's shell and terminal can impersonate the user. Where that matters, deny agents access to the
key directory and the decide command. Kernel-generated metadata contains no personal data;
recorded values can contain anything and should be reviewed before committing.
