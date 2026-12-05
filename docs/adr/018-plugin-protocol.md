# ADR-018: Tool manifests, operations and driver protocol

- Status: Proposed
- Date: 2026-12-05

## Context

ADR-025 replaces source and target plugins with a single manifest-defined tool. Discovery
can depend on the target, while the same driver can serve unrelated tools. Tool authors need
to reuse or replace migration infrastructure without implementing a server or changing the
verification authority (ADR-024).

## Decision

### Tool manifest

The host composes a tool from a manifest selected through trusted user configuration, not
by automatically executing manifests found in a checkout. A tool is not a process. Its
commands can be supplied by the runtime, the tool, or another explicitly referenced provider.

| Member | Meaning |
| --- | --- |
| `schema`, `name`, `version` | Schema `urn:ata-protocol:schema:manifest:0`, tool name and opaque nonempty version. The canonical manifest digest pins the composition. |
| `operations` | Required `discover` and `prepare`; optional `context`, `diagnose`, `plan`, `switch`. Each entry declares its mode and how it runs. |
| `components.drivers` | At most one driver each for `original` and `port`. Entries use the component fields below plus `name` and `execution`: `batch`, `sequence` or an `x-` shape negotiated by a compatible engine and driver. Only the host outside the kernel reads this field; the kernel never receives it. |
| `components.generators`, `components.verifiers` | Named components with `version`, `command`, `files`, optional `slots` and optional `inputs`. They offer inputs or additional evidence, not selections, approvals or verdicts. |
| `components.engines`, `components.engine` | Named engine components in the same form, with the key of the selected engine. When supplied, the two members occur together. Selection replaces execution infrastructure for this session, not a kernel check. |
| `files`, `lock_files` | Maps from binding names to paths. Name execution- or evidence-affecting files: executable implementations, scripts, active extensions and their dependencies, scenario inputs, policy and contract files, and the tool's ecosystem locks. |
| `required_commands` | Named prerequisites, each with a `check` argument vector and expected `identity`. The check must exit successfully and its stdout must match `identity`, ignoring one final LF or CRLF. Use the same resolved executable for the check and subsequent calls. |

Component `files` lists implementation keys from the manifest's file map. For other inputs,
the component's `inputs` object lists the keys it needs in each of `files`, `lock_files` and
prepared `artifacts`. Omitted lists are empty. The host resolves these references without
interpreting component-local slots. `bindings` includes the component's implementation files
and declared inputs, in separate `files`, `lock_files` and `artifacts` maps from local keys
to resolved absolute paths. Absent `slots` are passed as `{}`.

Tool, component, slot and binding names match the whole pattern `[a-z0-9][a-z0-9._-]*`.
Versioned object envelopes permit `x-` members using the same name pattern after `x-`;
named maps contain entries, not extension metadata. Extensions confer no authority.
Program data uses ADR-015, not plain configuration JSON. Readers reject duplicate object
members and support the ADR-015 nesting floor inside envelopes.

Launch an argument vector directly, with no shell or interpolation. Run manifest commands
from the manifest directory. Paths in the manifest, including an executable given as a
relative path, resolve there; a bare executable name resolves on the session's `PATH`.
Other arguments pass verbatim. File paths in commands or slots refer to bound files.
The tool manages its own environment and package locks; ATA installs nothing and performs
no dependency resolution. A prerequisite identity check is not a file-integrity check.

### Tool operations

Write one UTF-8 JSON object to stdin and close it; read one UTF-8 JSON object on stdout.
Stderr is diagnostic. The manifest schema version fixes the request and reply format.
The request carries `operation`, `session`, and `unit` when selected (`prepare` requires it).
`session` contains the absolute repository path `root`, the opaque side identifiers
`original` and `target`, and the absolute target workspace path `out`, all pinned at
enrollment (ADR-019). The session pins the identifiers' mapping to its selected sides.
`discover` gets `session.target` before unit selection; it can make a target-specific
discovery or explicitly refuse that target. Identifiers are not inferred from driver names
or languages.

On successful exit the reply is either `{"ok": ...}` or
`{"error":{"code":"unsupported-target","message":"This tool does not support the selected target."}}`
(the latter illustrates an explicit refusal). Validate the payload for the requested operation.
A timeout, nonzero exit, malformed reply or invalid payload fails the operation; none triggers
a fallback.

| Mode | Composition |
| --- | --- |
| `default` | Run the runtime-supplied `command` named by argument vector, not by a runtime-specific selector. |
| `own` | Run the tool's `command` without a default. |
| `refine` | Run the default `base` first. Give `command` the original request plus `default_output`, the validated `ok` payload. The command returns the replacement payload. Refuse if either stage fails. |
| `refine` with `append` | For `context` only, add the bound UTF-8 text file named by `append` to the default contribution instead of running a refinement command. |

| Operation | Success payload |
| --- | --- |
| `discover` | `{"units":[...]}` with distinct unit identifiers; an empty list is valid. An IDL is a separate optional tool artifact (ADR-017). |
| `prepare` | `{"artifacts":{...}}` mapping binding names to paths relative to `session.out`. Name each prepared output used for execution or evidence. Optional `port_artifact` designates a key from `artifacts` for the port executable or native artifact. The host resolves paths within the workspace and binds the files before use. |
| `context` | A contribution to the independently assembled ATA envelope, as specified below. |
| `diagnose`, `plan` | Structured findings or proposal contributions to the same envelope. There is no standard strategy or plan language. |
| `switch` | `{}`, acknowledging a tool-side action, not approval or any change to verification status. |

Unspecified optional operations are unavailable, not implicit defaults. In particular, the
agent still gets ATA context when a tool offers no `context` operation. Refuse before the
requested work when a needed operation, component, file, capability, execution shape or
prerequisite is missing or incompatible. Name what is unsupported. Do not launch unselected
engines or require drivers merely to discover units. Do not silently discard configured
evidence components from work that calls for them. Validate prepared outputs before launching
consumers, and refuse ambiguous resolution of an executable artifact rather than binding one
file and running another.

### Scenario Engine and drivers

The runtime host outside the kernel composes every engine request from the manifest. For
each side and selection the kernel supplies only the frozen ordered `{scenario_id, body}`
list and receives the reply; it never receives or parses `driver` or `execution`. The host
invokes the selected engine once per side and selection, by its manifest command using the
same one-object stdin/stdout framing and exit/error rules as tool operations. The request
has `schema` (`urn:ata-protocol:schema:engine-request:0`), `side` (`original` or `port`),
`scenarios` (that list), the engine's own `slots` and `bindings`, and `driver`. The `driver`
object contains `name`, `version`, `execution`, the resolved `command` argv (absolute
executable path), absolute working directory `cwd`, and the `root`, `slots` and `bindings`
passed to driver initialization below. The engine launches that command directly in the
given directory in its session environment.

The engine replies `{"ok":{"observations":[...],"failures":[...]}}`, using ADR-016
observation records and `{scenario_id, reason}` failure records, or the command `error`
reply if it cannot perform the exchange. An `ok` reply is not a completeness claim or verdict.
Reject a failure for an unassigned scenario id, a repeated failure for
the same id, or any reply containing both observations and a failure for the same id.
A failure record is scenario-level: every planned point of that scenario is `missing`
(ADR-020), with the failure reason. If the invocation fails, its scenarios' points are
`not-run`. The kernel checks the observed point keys and components against its own
selection; no engine can change that selection or bypass baseline reproduction or comparison.
The host does not supply baselines, expectations, held-out labels, pool provenance or
comparison policy in execution requests.

The engine starts a driver for one side of one session. Drivers use JSON-RPC 2.0 over UTF-8
NDJSON on stdin/stdout (one LF-terminated message per line). Stderr is diagnostic. One request
is in flight at a time; its reply must match the id and have exactly one of result or error.
A malformed reply, premature EOF or timeout fails the call and terminates the driver
connection; a valid RPC error fails the call. The first call is `initialize`.

| Method | Parameters | Result |
| --- | --- | --- |
| `initialize` | Offered `protocols`, `side`, absolute `root` for driver-local relative paths, `slots` passed unchanged (or `{}`), and `bindings`: `files`, `lock_files` and `artifacts` maps from local keys to resolved absolute paths, restricted to this driver. | Selected `protocol`, driver `name`, `version`, `execution`, supported `observations`. |
| `execute` | Under `ata-driver/0` (`batch`), the assigned list as `scenarios`, each with `scenario_id` and `body`. | `observations` and `failures` in the engine reply shapes above. |
| `begin` | Under `ata-driver-sequence/0` (`sequence`), `scenario_id` and `step_count` (the positive length of the scenario's `steps` array). Start fresh driver-managed scenario state; only one scenario can be active. | `null`. |
| `step` | Under `ata-driver-sequence/0`, `scenario_id`, `index` (zero-based consecutive step index), `step` (the ADR-016 step), and `points` (point names mapped to their declared `components` arrays, empty if none are anchored here). | `{"observations":[...]}` for exactly those points, captured after this step, or `{"failure":{"reason":"…"}}` if the scenario cannot continue. |
| `shutdown` | `{}` | `null`, then successful exit. |

The engine offers a protocol for the declared shape and checks the negotiation against the
manifest: protocol, driver name and version, shape and declared observation capabilities.
A negotiated capability does not enable observations omitted from the manifest. In a sequence
the driver retains state between steps, captures before accepting the next step, and discards
scenario state on the last step or a scenario failure. Buffer captures until the scenario
completes; on failure discard its captures and return a failure entry with its id.
Steps out of order or outside an active scenario are protocol errors, not requests to retry
or reset. Only the engine and driver interpret steps or negotiated shape names.

A program exception can produce `result.error`; a driver or infrastructure failure cannot.
A call-wide driver failure is an RPC error and the engine must fail the invocation rather
than present it as completed. Failure entries are diagnostics, not observations. The kernel
pairs observation records by their declared scenario and point keys, not arrival order.

### Configured external checks

For each required check configured in the gate policy (ADR-021 defines its id, kind,
verifier, scenario scope and required bindings), invoke that verifier's pinned command
once with the same command framing. The request carries `schema`
(`urn:ata-protocol:schema:verifier-request:0`), the `check` id and `kind`, the `verifier`
identity, the check's resolved `scenario_ids` in canonical set order, the `bound` digest
map for its required binding roles, and the verifier's `slots` and `bindings`. The
verifier receives the scope and inputs authorized for this check, not a held-out partition
assignment.

A successful reply is one `{"ok":{"claim":"…","status":"pass"}}` (or status `fail`).
Other outcomes follow command failure rules and cannot satisfy the check. The claim is
descriptive. The host associates the reply with this invocation and supplies the configured
`check`, kind, identity, scenario-set digest and input bindings in the evidence item.
A verifier cannot relabel its reply or supply multiple results for this invocation.

### Slots, scope and evidence binding

A component documents and interprets its own slots, such as translators, observers or
environments. Only two driver slots have shared meaning:

- `value_codec` selects a binding key listed in the driver's `files` and resolved through
  `bindings.files` for native ↔ ADR-015 value conversion. The driver defines the codec ABI
  and documents its default when no codec is selected. A codec that cannot load or
  represent a required value does not fall
  back to another codec. Tools can add native types and extension values without changing ATA.
- `observations` declares supported component names: `result`, `args_after`, `stdout` or
  `x-` extensions as in ADR-016. Absence declares none. Extension observations are data,
  not ignorable metadata. Drivers may implement new observations without changing the kernel.

Resolve composition per tool and per session. A launched instance receives only its own
configuration and bindings. The same driver implementation reused by concurrent sessions
does not share a process or mutable codec state between them. Scope separates behavior, not
privilege; installed tools and ports may still be able to read repository files.

Use `sha256:` with lowercase hex; hash JSON artifacts over RFC 8785 canonical text with
canonical ADR-015 values, and files over their bytes. A component's `{name, version, digest}`
uses the declared driver `name` or the named component's map key. Compute its digest over the
canonical map from the component's listed file binding keys to file digests, even for one
file. Include implementations and active extensions in that map.

Bind evidence to the canonical manifest and every named file and lock file, not just those of
the selected components. Project file, lock and prepared bindings to `file.<key>`,
`lock.<key>` and `prepared.<key>`, respectively. Reserve `manifest`, `contract`, `baseline-set`,
`port-artifact` and `scenario-pool` for their semantic roles. If execution uses a prepared
port executable or native artifact, preparation must designate it with `port_artifact`
so the host also binds its byte digest at `port-artifact`. Refuse a missing, unresolved
or inconsistent designation. A named contract file's byte digest does not replace the
approved contract's canonical digest. Refuse collisions and unresolved references before
launch or, for prepared artifacts, before use. A changed binding during collection invalidates
that run; a changed binding later invalidates the evidence that depended on it.

The gate binds the session, target and approved contract in addition to its other inputs
(ADR-021). Baseline identity is source-only (ADR-019, ADR-026). Bindings identify which inputs
were required; they are not proof of execution.

### Agent context

The workflow supplies a versioned `ata.agent-context/0` envelope, independent of agent or
harness. It includes `unit`, session `counterpart` identities, workflow `phase` and kernel
`status`. Ordered `items` have `id`, `source`, `severity` (`error`, `warning` or `info`),
`category` and `message`. They may carry a contract outcome, location, visible evidence
values (distinguishing baseline, expectation and port), or safe artifact references.
An observation location identifies the scenario and uses ADR-020's point-qualified path for
a value location. File locations and references are relative to the repository root.
`text` entries carry `source` and `body`; `data` is keyed by source namespace. Sources are
`ata` and `tool:<name>`; item categories are namespaced to their source.

Build the ATA portion from the kernel's read-only visible projection and the relevant target
workspace state after partitioning. Do not expose unreleased held-out inputs, observations
or references that resolve to them through context or other agent-facing results.

Each `context` command receives the ordinary operation request with `unit` and `context`
(the read-only ATA envelope). A refinement command additionally receives `default_output`,
the base command's validated contribution. All modes return `{"ok":{...}}` with the same
contribution shape: optional `items` (envelope items without `id` or `source`, with local
category names), `text` (an array of strings), and `data` (an object in the tool's namespace).
In `default` use the default contribution; in `own` use the tool's contribution; in `refine`
use the replacement contribution, or the base contribution with the appended text. No mode
can replace ATA's envelope. The host stamps sources and deterministic ids, namespaces
categories and data, and adds the contribution without altering ATA fields or items.
A failed, malformed or oversized contribution is an explicit error, not silent truncation
or omission. Contributions are suggestions, not evidence or approvals.

Identical logical inputs produce the same canonical envelope bytes for all harnesses.
Harness identity, timestamps, process ids and invocation details are not inputs.
`notes/draft-agent-context.md` documents the H10 delivery experiment; its preliminary
operation and location examples do not define this wire format.

## Why

Commands keep ordinary operations small and language-neutral. Drivers alone need a persistent
connection to retain execution state and amortize setup. Binding components and composing
them in the session lets tools share code without sharing extensions or controlling verdicts.

## Rejected alternatives

- Source and target RPC roles: impose target-blind analysis without adding a trust boundary.
- Repository-driven executable selection, shell strings or a required SDK: hide the program
  being executed or impose a platform or language on tool authors.
- A global extension registry, generic hook API or silent fallback: leaks tool-specific
  behavior across sessions or pretends unsupported work succeeded.
- An engine-owned verdict: cannot independently account for omitted scenarios or judge its
  own observations.

## Consequences

ADR-025's command boundary replaces tool-operation JSON-RPC; driver JSON-RPC remains.
The same tool can supply context to different harnesses without changing its files, and
two tools can select different codecs for the same driver in simultaneous sessions.
P2 can select an alternative planner and either of two engines from one manifest while
leaving other sessions unchanged. Kernel completeness, comparison and applicable held-out
checks can catch omissions and wrong fabrications, even with passing external evidence.
Correct fabrications and hidden retries can look identical to honest execution in final
observations. Actual calls, loaded artifacts and retries require independent host or driver
boundary evidence; an engine's own report is not that evidence.
