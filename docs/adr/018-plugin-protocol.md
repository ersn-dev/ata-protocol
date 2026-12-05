# ADR-018: Tool manifests, operations and driver protocol

- Status: Proposed
- Date: 2026-12-05

## Context

ADR-025 makes the manifest the tool's integration point. Start with shipped common
capabilities; language-specific implementations can be developed, shared and reused
independently. This ADR specifies exchanges, not architectural layers or a checklist
of extensions.

## Decision

### Tool manifest

The host uses a manifest chosen through trusted user configuration. It does not
automatically run manifests found in a checkout and executes only explicitly referenced commands.

| Member | Meaning |
| --- | --- |
| `schema`, `name`, `version` | Schema `urn:ata-protocol:schema:manifest:0`, tool name and opaque nonempty version. The canonical manifest digest pins the composition. |
| `operations` | Required `discover` and `prepare`; optional `context`, `diagnose`, `plan`, `switch`. Each entry declares its mode and how it runs. |
| `components.drivers` | How to execute scenarios on `original` and `port`: at most one entry per side, with `name` and `execution` (`batch`, `sequence` or an `x-` shape supported by the engine and driver) in addition to the shared entry fields. |
| `components.generators`, `components.verifiers` | Named entries for scenario inputs or additional checks. Neither can select scenarios, approve decisions or issue verdicts. |
| `components.engines`, `components.engine` | Named execution implementations and the key of the selected one; specify both or neither. See the engine request below. |
| `files`, `lock_files` | Maps from binding names to paths. Name execution- or evidence-affecting files: executable implementations, scripts, active extensions and their dependencies, scenario inputs, policy and contract files, and the tool's ecosystem locks. |
| `required_commands` | Named prerequisites, each with a `check` argument vector and expected `identity`. The check must exit successfully and its stdout must match `identity`, ignoring one final LF or CRLF. Use the same resolved executable for the check and subsequent calls. |

Entries under `components` have `version`, `command`, `files`, optional `inputs` and
optional `slots`. `files` lists implementation keys. `inputs` lists keys from `files`,
`lock_files` and prepared `artifacts`, defaulting each list to empty. The host passes
the implementation files and declared inputs as `bindings`: separate `files`, `lock_files`
and `artifacts` maps from local keys to absolute paths. It passes `slots` (or `{}`) unchanged.

Tool, component, slot and binding names match the whole pattern `[a-z0-9][a-z0-9._-]*`.
Versioned object envelopes permit `x-` members using the same name pattern after `x-`;
named maps contain entries, not extension metadata. Extensions confer no authority.
Program data uses ADR-015, not plain configuration JSON. Readers reject duplicate object
members and support the ADR-015 nesting floor inside envelopes.

Launch an argument vector directly, with no shell or interpolation. Run manifest commands
from the manifest directory. Paths in the manifest, including an executable given as a
relative path, resolve there; a bare executable name resolves on the session's `PATH`.
Other arguments pass verbatim. File paths in commands or `slots` refer to bound files.
The tool manages its own dependencies (ADR-025). Prerequisite checks do not verify file integrity.

### Tool operations

Write one UTF-8 JSON object to stdin and close it; read one UTF-8 JSON object on stdout.
Stderr is diagnostic. The manifest schema version fixes the request and reply format.
Requests carry `operation`, `session`, and the selected `unit` if any (`prepare` requires
it). The `session` has absolute paths `root` (repository) and `out` (target workspace), and
opaque side IDs `original` and `target`, with meanings pinned at enrollment (ADR-019).
`discover` receives the target before unit selection and may explicitly refuse it; never
infer side IDs from driver names or languages.

Successful exits return one validated `{"ok": ...}` or `{"error":{"code":"…","message":"…"}}`
(for example, code `unsupported-target`). Timeout, nonzero exit, malformed replies and
invalid payloads fail the operation without fallback.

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

Omitted optional operations are unavailable; ATA context does not depend on a tool `context`
operation. Before requested work, refuse missing or incompatible requirements and name
what is unsupported. Discovery does not require drivers. Run only the selected engine,
and do not skip configured inputs or checks the work calls for. Before use, validate
prepared outputs and reject ambiguous artifact resolution; bind what actually runs.

### Scenario Engine and drivers

The host invokes the selected engine once per side and selection, using the operation
command framing and failure rules. The kernel supplies the frozen ordered
`{scenario_id, body}` list and receives the reply, not execution configuration. The
request has `schema` (`urn:ata-protocol:schema:engine-request:0`), `side` (`original`
or `port`), `scenarios`, the engine's `slots` and `bindings`, and `driver`. The
`driver` object has `name`, `version`, `execution`, resolved `command` argv (absolute
executable), absolute `cwd`, and the `root`, `slots` and `bindings` for initialization.
The engine runs that command directly in the given directory and session environment.

The reply is `{"ok":{"observations":[...],"failures":[...]}}` or the command error.
Observations use ADR-016; a failure is `{scenario_id, reason}` with no observations for
that scenario. Reject unassigned or repeated failure IDs, or a failure accompanied by
observations for the same scenario. A scenario failure leaves every planned point of that
scenario `missing` with that failure reason. A failed invocation leaves its points `not-run` (ADR-020). An
`ok` reply is not a completeness claim. The request excludes baselines, expectations,
held-out labels, pool provenance and comparison policy (ADR-021).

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

A program exception may be `result.error` (ADR-016). A call-wide driver failure is an RPC
error and fails the engine invocation, not a successful reply with scenario failures.

### Configured external checks

Invoke each check required by policy once with its pinned command (ADR-021). Use the
operation command framing. Send `schema` (`urn:ata-protocol:schema:verifier-request:0`),
`check` ID, `kind`, `verifier` identity, authorized `scenario_ids` in canonical set order,
the required `bound` digest map, and the program's `slots` and `bindings`. Do not send
partition membership.

The reply is `{"ok":{"claim":"…","status":"pass"}}` or status `fail`. The host binds one
reply to this invocation's check ID, kind, identity, scope digest and input bindings
(ADR-021). The program cannot relabel its result; command errors do not satisfy the check.

### Configuration and evidence binding

`slots` is the wire field for local configuration, not a universal extension mechanism.
Only these driver settings have shared meaning:

- `value_codec` selects a binding key in the driver's `files`, resolved through
  `bindings.files`, for native ↔ ADR-015 conversion. The driver documents its ABI and
  the default when no codec is configured. If the selected codec, default or configured,
  fails to load or cannot represent a required value, do not fall back to another codec.
- `observations` declares supported names (`result`, `args_after`, `stdout` or `x-`
  extensions; ADR-016). Omission declares none.

Resolve composition per tool and session. Each instance receives only its own configuration
and bindings. A driver reused by concurrent sessions does not share a process or mutable
codec state between them. This is not privilege isolation (ADR-025).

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

ADR-019 defines source-only baseline identity; ADR-021 defines the target-bound gate.
Bindings identify required inputs; they do not prove execution.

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

Identical logical inputs produce the same canonical envelope bytes across harnesses.
Harness identity, timestamps, process ids and invocation details are not inputs.

## Why

One-shot commands need no server or SDK. The persistent driver connection supports state
across calls. Scoped configuration permits reuse without sharing state or verdict authority.

## Consequences

P2 must exercise planner and engine replacement and simultaneous use of the same driver
with different codecs. Comparison and completeness can catch missing or wrong observations
but cannot establish actual calls, loaded artifacts or retries. Those require evidence
independent of the selected engine.
