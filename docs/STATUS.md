# Status

What works, and what has been tested.

**Verified**: run end to end on code someone else wrote. **Tested**: covered by this repository's
tests on its own fixtures. Anything else is not claimed.

| Part | State | Evidence |
| --- | --- | --- |
| Workspace skeleton (crates, lints, layering) | Tested | `python scripts/check.py` runs formatting, lint, Rust and Python tests, and fixture checks |
| `ata` CLI, `ata-mcp` | Tested | End-to-end tests drive the real binaries with a test-only draft tool and the Python function driver: manual loop, evidence invalidation after a target or baseline edit, `decide` refused without a terminal, automatic `ata port` with retry; MCP negotiation, no decide tool, and an unapproved mismatch fails the gate |
| Value encoding ([data-model](spec/data-model.md), [ADR-015](decisions.md#adr-015)): `schemas/value.schema.json`, reader and canonical writer in `ata-types` | Tested | `conformance/value/cases.json` covers reader, writer, schema and 1024-deep input; `conformance/digest/` checks canonical identity independently of input spelling |
| Optional neutral IDL ([data-model](spec/data-model.md), [ADR-017](decisions.md#adr-017)) | Tested | `conformance/idl` exercises the reader, canonical writer and schema; the runtime does not require an IDL |
| Comparison ([verification](spec/verification.md), [ADR-020](decisions.md#adr-020)): `ata-compare` | Tested | `conformance/compare` fixtures and the `Comparator` contract test |
| Tool discovery and runner–driver boundary ([tool-protocol](spec/tool-protocol.md), [ADR-018](decisions.md#adr-018)): `ata-runtime`, `ata-host` | Tested | Draft tool manifest discovery, batch and sequence drivers, malformed replies, timeout, EOF, mismatched reply IDs, duplicate members and stale prepared artifacts |
| State, gate and kernel API ([state-and-trust](spec/state-and-trust.md), [verification](spec/verification.md)): `ata-store-fs`, `ata-kernel` | Tested | `conformance/state` incl. HMAC vectors; store tests: canonical-checkout enrollment lookup, session-digest pinning (altered/removed session rejection), local authority directory outside checkout (including `..` after a symbolic link), refused re-initialization after deleted `.ata/` until the named enrollment is removed, crash durability; kernel tests with in-memory sides: forged approval, unsigned or foreign gate, revision drift, edited baseline, interrupted record, lock contention, and zero-baseline `new-requirement` gating |
| Orchestrator (`ata-orchestrator`), agent invocation, fake launcher | Tested | In-memory kernel tests (retry, attempts exhausted, never decides) and an end-to-end `ata port` run with `ata-fake-launcher` reaching `verified` |
| [Product architecture and verification boundary](spec/architecture.md) ([ADR-023](decisions.md#adr-023), [ADR-024](decisions.md#adr-024)) | Accepted (revised 2026-12-06) | This branch uses draft tool manifests, scenario inputs and point-keyed evidence. Gate policy, hidden partitioning, and configured checkers are accepted in [verification](spec/verification.md) ([ADR-029](decisions.md#adr-029)). |
| Gate policy, hidden partitioning, and configured checkers ([verification](spec/verification.md), [ADR-029](decisions.md#adr-029), [#18](https://github.com/ersn-dev/ata-protocol/issues/18), [#53](https://github.com/ersn-dev/ata-protocol/issues/53), [#63](https://github.com/ersn-dev/ata-protocol/issues/63)) | Tested (Accepted) | Implemented and exercised end-to-end: `schemas/policy.schema.json`, `conformance/policy/cases.json` (40 policy validity and 13 checker identity digest vectors checked by Rust and JS runners), external kernel-private storage in `ata-store-fs`, `set-policy` approval lifecycle, `ata checkers` / `data.ata.checkers` identity listing, kernel hidden partitioning and secrecy, with one partition persisted per bound policy, contract, baseline set, and eligible scenario set and reused across gates (`crates/kernel/tests/contract.rs`), `components.checkers` / `checker-request:0` in `ata-host`, and end-to-end runtime/disk-secrecy tests (`crates/runtime/src/tool_tests.rs`). Hidden withholds kernel results, not scenario inputs or baselines, until execution isolation ([#49](https://github.com/ersn-dev/ata-protocol/issues/49)). Checks pin the checker's `{name, digest}`; a checker whose manifest entry or files changed after approval fails the gate without running. |
| Standard check kinds and checker conformance ([verification](spec/verification.md) §6.6, [tool-protocol](spec/tool-protocol.md) §2.5, [ADR-030](decisions.md#adr-030), [#107](https://github.com/ersn-dev/ata-protocol/issues/107)): `no-recorded-answers`, `no-original-invocation`, `tests-not-reduced`, `error-paths-exercised`, `no-abort-on-error`; checker `kinds` declaration; tool-supplied conformance cases | Proposed | Not implemented. The policy, evidence, checker-request and manifest schemas accept the kinds and `kinds`; the policy reader in `ata-types` and the host still accept only `differential` and `x-` kinds, the host does not enforce `kinds`, and no conformance runner exists. No conformance vectors yet |
| Python function driver (prototype P0, `drivers/python-function/`): runner–driver JSON-RPC, batch `execute`, codec slot (default and rust-anything import profile) | Tested | Unit tests over the real driver process; equivalence with rust-anything 47d5302 recordings: 1053 textkit rows and 1286 rows of an effects module (`args_after`, keyword-argument changes, `stdout`, errors after effects), every row equal, one `execute` call per corpus |
| Host (prototype P1a, `ata-host`) and draft tool manifests: the kernel drives a Python-driver-backed original and target through the existing side interfaces; tool `tools/textkit-pyo3` | Verified | rust-anything 47d5302's PyO3 target implementation of five textkit functions (1053 recorded and 397 hidden rows) and 12 planted wrong targets: per-row verdicts equal rust-anything's own driver, the same 11 of 12 caught; warm compare 0.26 s and record 0.20 s for 1053 rows. Measured on the author's machine; the CI test uses a small pool and skips the native target unless `ATA_TEXTKIT_NATIVE` points to a built `textkit_rs` package. One call and one observation point per case; hidden data is a separate unit, not a kernel partition |
| Cross-language target reuse (prototype P3, [#19](https://github.com/ersn-dev/ata-protocol/issues/19)): tool `tools/textkit-go` with a tool-local Go `ata-driver-batch/0` driver that `prepare` links with the target package into one executable, launched as `{"artifact": "driver"}` and bound as `target_artifact` (single process, no launch-time compilation, [#75](https://github.com/ersn-dev/ata-protocol/issues/75)) | Tested | `textkit-go` and `textkit-pyo3` give the same original revision for both units; a session recording either tool yields the same baseline digest. The runtime test gates the correct target and rejects mutant M01 at `after-call` on a 60-row subset; it runs when `go` is on `PATH` and approves a contract that compares error kinds but not messages, because CPython's error text differs between versions (3.11 vs 3.14 for `ZeroDivisionError`) and the recording interpreter is not bound. Measured on the author's machine, not by a committed test: the Go target fixture equals the Python original on all 1053 recorded and 397 hidden rows, and 11 of 12 planted Go mutants differ on at least one row (M09 is equivalent by design) |
| Point-keyed verification and migration contracts ([data-model](spec/data-model.md), [verification](spec/verification.md)): scope each rule to a scenario and observation point; approve contracts through the user decision channel; recover and re-approve after untrusted history | Tested | Kernel tests exercise baseline reproduction with approved exclusions, non-vacuity, recovery, contract binding and evidence resolution. The P4 HTTP fixture (`tools/http-service`, `drivers/http-sequence`) covers multi-step and multi-point scenarios, wrong targets, permitted differences and incomplete evidence. |
| Dishonest-driver controls (prototype P2a/H11, `ata-host`): the built-in runner sends each scenario once; `tools/calc/drivers/dishonest.py` wraps the honest Python driver as a misbehaving target driver | Tested | `crates/runtime/src/calc_tests.rs`: honest drivers gate; a driver that skips a scenario fails completeness, one that fabricates a value fails comparison while an honest tool on the same files passes; a driver copying baselines from `.ata/objects` passes a wrong target (a demonstrated limit); a driver omitting a declared capability fails negotiation. A retry inside a driver is not detected (state-and-trust §8). Single-step call scenarios only |
| Host commands ([tool-protocol](spec/tool-protocol.md) §2.4, §5.3, [#75](https://github.com/ersn-dev/ata-protocol/issues/75), `ata-host`): a command whose executable is `ata` launches the `ata` next to the running host, never a `PATH` entry; evidence binds the host identity `{version, digest}` (target revision, baseline when the original driver is a host command, checker identity). Host subcommands so far: the default operations and `ata driver command` (rows below) | Tested | `crates/host/src/manifest/tests/host_command.rs`: launch resolution against a `PATH` decoy; host bytes change only the revisions and checker identities that name the host |
| Default operations and pool authoring ([tool-protocol](spec/tool-protocol.md) §2.1, §3.2–3.3, [#38](https://github.com/ersn-dev/ata-protocol/issues/38), `ata-host`, `ata`): `ata operation discover` returns the manifest's `scenario_pools` units; `ata operation prepare` runs the optional `slots.build` step in the workspace and binds `slots.artifacts`; `ata scenarios encode` writes a canonical pool from scenario bodies. `tools/calendar` and `tools/ledger` have no operation scripts | Tested | `crates/cli/tests/default_operations.rs` runs the real `ata`: an ad-hoc tool with a build step and an encoded pool fails a wrong build and gates the right one; `tools/calendar` discovers, records and gates on default operations. Unit tests in `crates/host/src/default_operation` and `crates/cli/src/scenarios.rs` cover refusals (bad slots, failed build, repeated or invalid scenarios) |
| Command driver ([data-model](spec/data-model.md) §2.7, [ADR-016](decisions.md#adr-016), [ADR-025](decisions.md#adr-025), [#38](https://github.com/ersn-dev/ata-protocol/issues/38)): host subcommand `ata driver command` (`crates/cli`), batch or sequence; runs a program per `run` step without a shell, in a fresh run directory per scenario, with a cleared environment; observes `stdout`, `stderr`, `exit_code` and declared output `files` | Tested | Unit tests over the driver loop (both protocols, run-directory isolation, environment, timeout, signal, malformed requests and slots, `conformance/command` vectors); `crates/cli/tests/command_driver.rs` runs the real `ata` with both manifest sides on `["ata", "driver", "command"]`: a faithful port passes the gate, a defective one fails on `stdout` and `exit_code` |
| Command binding references and vendored components ([tool-protocol](spec/tool-protocol.md) §2.2, §2.4, §5.3, [#75](https://github.com/ersn-dev/ata-protocol/issues/75), `ata-host`): argv elements `{"file": key}` and `{"artifact": key}` (target driver only); bound paths through symbolic links hash the linked bytes; `tools/calc` vendors its driver under `vendor/` and has no repo-relative path | Tested | `crates/host/src/json.rs` and `manifest/tests/references.rs`: reference scope, a moved referenced file keeps the original revision, an artifact-launched driver runs and a change during collection fails the run; `crates/host/tests/schema_conformance.rs`; `conformance/policy` vectors for a reference, a moved file and a symlinked file; `crates/runtime/src/calc_tests.rs` gates a tool-root tool with a vendored copy and with a symlinked driver, with equal revisions; symlinks on Windows are untested |
| `prepare` `target_artifact` binding (prototype P2a/H11, `ata-host`): a tool designates the prepared artifact that is the target executable; its bytes enter the target revision | Tested | `crates/host` unit test (`target_artifact` validation and binding in the target revision); `tools/calc` |
| Agent context envelope, `ata_context`, and `agent.invoke` ([tool-protocol](spec/tool-protocol.md), [ADR-028](decisions.md#adr-028)): `schemas/agent-context.schema.json`, kernel agent projections and review-phase guards, tool `operations.context`, canonical launcher request/reply, and a one-off multi-client probe | Tested | `conformance/agent-context/cases.json` and `conformance-js/agent-context.test.mjs`; kernel, host, runtime, MCP, orchestrator, and CLI tests; unified live H10 probe (`Codex CLI 0.174.0`, `agy 1.5.26`, `omp 19.4.9`) received byte-identical `urn:ata-protocol:schema:agent-context:0` envelopes (`sha256:37819a36…`) from the same read-only `inc` fixture with zero provider branching (`h10_passed: true`, `received_bytes_equal: true`). Fixture is fully visible (hidden partitioning belongs to [ADR-029](decisions.md#adr-029)); `ata_context` does not cache comparison results |
| Extended migration contracts and behavior coverage (prototype P1b, [data-model](spec/data-model.md), [ADR-027](decisions.md#adr-027)): `may-differ` (`differs-as-allowed` / `match`), baseline-free `new-requirement` via `new_requirement_scenarios` (`meets-requirement`), `ata_context` contract projection, and `tools/behaviors/` | Tested | `crates/kernel/tests/contract.rs` (39), `crates/runtime/tests/p1b.rs` (5: all 5 behavior kinds—error semantics, mutable args/`args_after`/`kwargs_after`/`stdout`/mutation-before-error, local dependency binding & staleness, nested ordered maps/collections, and H7 categories—with E1–E6 wrong targets all rejected at exact locations and `drivers/python-function/` unchanged), `crates/runtime/src/tool_tests.rs`, `conformance/` vectors and `conformance-js/*.test.mjs` (225/225 Node tests), and `scripts/check.py` |

## Implemented profile

These are gaps in the reference runtime, not changes to the accepted standard.

  Nonempty `required_commands` are not implemented. Draft configuration keys such as `x-env`
  affect execution in this implementation ([#33](https://github.com/ersn-dev/ata-protocol/issues/33), [#37](https://github.com/ersn-dev/ata-protocol/issues/37)). Scenario inputs come from the
  `scenario_pools` member ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)); `components.generators` is not a manifest member, while `components.checkers` runs policy-configured external checks under `urn:ata-protocol:schema:checker-request:0` ([#18](https://github.com/ersn-dev/ata-protocol/issues/18)).
- Gate verification implements `preserve`, `may-differ`, `excluded`, `must-change`, and
  `new-requirement` (both alongside a recorded baseline and in purely zero-baseline units
  via `new_requirement_scenarios` in fresh trusted history).
- The store authenticates log history, binds local enrollment strictly to the canonical
  checkout path, pins the canonical `.ata/session.json` digest, checks the locally pinned
  head, and enforces that the local authority directory resolves outside the checkout.
- The runtime is not a sandbox. A tool that can read the baseline can fabricate a matching
  observation. On Unix every launched command (tool, driver, checker, agent launcher)
  runs in its own process group, killed on every exit path including success; a descendant that
  moves to another group or session escapes. On Windows commands run in a Job Object that is
  terminated the same way. Reply bounds, non-normative and failing the operation with the child
  killed: 1 MiB per tool operation reply and per agent stdout, 16 MiB per driver JSON-RPC
  line. Agent stderr keeps a 64 KiB tail with a truncation flag and dropped byte count. Tool
  and driver stderr stays inherited. The command driver fails a scenario whose captured stream
  or output file exceeds 4 MiB, and bounds each step to 10 seconds unless `timeout_seconds`
  sets another limit; the host still bounds each driver call to 30 seconds, so a long batch
  needs `sequence` execution.
  ATA does not insert a shell; on Unix the native launcher can still interpret an executable
  file rejected by the kernel as an unrecognized executable format.

## Architectural coverage and limits

Axes exercised by prototypes (`P0`, `P1a`, `P1b`, `P2a`, `P4`), kernel trust tests, and conformance fixtures versus areas not yet exercised. Planned probes and open work are tracked in GitHub Issues.

| Axis | Covered so far | Not yet exercised |
| --- | --- | --- |
| Execution shape | One-step calls in a batch (`P0`, `P1a`, `P1b`); stateful multi-step, multi-point HTTP sequences (`P4`) | Events, async and streams without a step anchor; long-running and UI sessions; passive capture |
| Interface correspondence | Same names and call shapes on both sides | Renamed or reshaped interfaces; behavior-level steps expanded differently per side (translators, [ADR-026](decisions.md#adr-026)) |
| Comparison semantics | Canonical equality with `may-differ`, `excluded`, `must-change`, and `new-requirement` (`P1b`, `P4`); extension values compared by canonical payload (`P2a`) | Tolerances (cannot be expressed by single-value encoding alone); unordered results and null semantics; relational and property checks |
| Baseline and oracle | Reproduced baselines (`P1a`, `P1b`, `P4`); user-authored `must-change` (`P4`) and `new-requirement` via `new_requirement_scenarios` (both with a recorded baseline in `P1b` and in purely zero-baseline units) | Observed baselines from passive capture; expectations derived from a baseline by an approved mapping |
| Determinism and environment | Deliberately deterministic originals (`P4`) | Real originals with volatile fields under [ADR-021](decisions.md#adr-021) exclusions; locale, clock and container as inputs |
| Observation surface | Return values, errors, mutable args/`args_after`/`kwargs_after`, `stdout`, mutation-before-error (`P0`, `P1b`); HTTP status, headers and body (`P4`); program `stdout`, `stderr`, exit codes and declared output files (command driver tests) | Environment, persisted database state, outgoing calls |
| Values across runtimes | Python originals with default and tool codecs (`P0`, `P1b`, `P2a`), nested ordered maps/collections (`P1b`) | Non-Python originals and targets (`undefined`, `-0`, `BigInt`, non-string map keys, decimals, culture-dependent formatting) |
| Runtime without a ready driver | Python function driver, HTTP sequence driver; the command driver for any program run from a command line | A runtime without a ready driver, integrated by a tool written for one migration |
| Unit topology | Per-unit verification (including local dependency binding & staleness in `P1b`) | Changes crossing units (renamed exports and callers); one original unit split across services |
| Non-behavioral evidence | Kernel contract tests and end-to-end runtime tests exercise `set-policy`, `components.checkers` (`checker-request:0`), host-stamped `EvidenceItem`s, and hidden secrecy ([ADR-029](decisions.md#adr-029)) | Real-world third-party type checkers and linters integrated via `components.checkers` |
| Same language, changed environment | None | Dependency or framework upgrades and refactors with the original from an older revision or environment |
| Real third-party code | rust-anything's recorded fixtures (`P1a`) | Independent real-world library migrations outside reference fixtures |

## Platform verification and support

The product targets full runtime support on Linux, Windows and macOS, each on x86_64 and
ARM64. **No target is Tier 1 (supported) yet.** Tier 1 requires native full checks,
verified platform-specific guarantees and a tested release artifact. Tier 2 means full
native checks have passed, with remaining guarantee or release gaps. Tier 3 means only
native core checks have passed. A cross-build or a scheduled job alone does not qualify
for either tested tier.

| Target | Native checks observed | Configured native CI set |
| --- | --- | --- |
| Linux x86_64 | Tier 2: full checks passed locally and in hosted CI | Full |
| Linux ARM64 | Tier 2: full checks passed in hosted CI | Full |
| Windows x86_64 | Tier 3: native core checks passed in hosted CI | Core |
| Windows ARM64 | Tier 3: native core checks passed in hosted CI | Core |
| macOS ARM64 | Tier 3: native core checks passed in hosted CI | Core |
| macOS x86_64 | Cross-check only | Core |

The `main` push run `48132921351` at `e3b2120` (2026-12-08) passed the Linux x86_64 and
Linux ARM64 full checks, Windows x86_64, Windows ARM64, and macOS ARM64 native core checks,
four Windows/macOS cross-Clippy targets, and the Rust MSRV check. `Core` runs the types,
kernel, comparison and filesystem-store tests plus the independent JavaScript conformance
checks; it does not run the full runtime suite.

Private PRs run the Linux x86_64 and Windows x86_64 native sets. Pushes to `main` add
Linux ARM64, macOS ARM64 and Windows ARM64; the schedule exercises all six. Public PRs
exercise all six with the same runner definitions. The core jobs do not establish
crash durability, key privacy or full runtime support: Windows still lacks durable
directory publication and a verified private signing-key location. Linux and macOS
also need process-tree termination evidence before a Tier 1 claim.
