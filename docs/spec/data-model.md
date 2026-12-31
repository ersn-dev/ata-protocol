# Data Model

This document defines ATA's canonical value model and JSON encoding, scenario and observation records, migration contracts, and path selector syntax.

## 1. Canonical Value Model & JSON Encoding (ADR-004, ADR-005, ADR-015)

- **Schema:** `urn:ata-protocol:schema:value:0` ([value.schema.json](../../schemas/value.schema.json))
- **Conformance:** [value/cases.json](../../conformance/value/cases.json), [digest/cases.json](../../conformance/digest/cases.json)

Observations record **what happened** in the canonical value model, not native representation details (ADR-005). Representation constraints—such as integer width and signedness, float precision, fixed array lengths, or pointer/length pairs—remain with the manifest and its drivers, keeping recorded evidence portable across targets.

### 1.1 Core Types & Tagged Extensions

Every value belongs to one of **eight core types** or a **tagged extension**:

- Core types: `null`, `bool`, `int`, `float`, `string`, `bytes`, `list`, `map`.
- Extension values: encoded as `$x-<name>`, where `<name>` matches `[a-z0-9][a-z0-9._/-]*` over the whole string (no trailing newline). Its payload is opaque JSON subject to the portable plain-JSON rules in §1.5. The kernel preserves valid extension tags and payloads without interpreting their native meaning and compares them byte-for-byte in canonical form (unless a future decision supplies a comparator).
- Reserved future official tags (e.g., `$decimal`, `$id`, `$ref`, `$opaque`) are invalid until defined by their own accepted specification.

### 1.2 Tagged Object Rule & Value Encodings

**A plain JSON object is never data.** Any JSON object in a value position is a *tagged value* with:

- Exactly one member whose name starts with `$` (the tag), and
- An optional `native` member holding a JSON string note (preserving source type context for review; ignored when a target is compared, but not when a baseline is reproduced).

Any other JSON object shape in a value position is invalid.

| Type | Short Form | Tagged Form | Normative Rules |
| --- | --- | --- | --- |
| `null` | `null` | `{"$null": null}` | — |
| `bool` | `true`, `false` | `{"$bool": true}` / `{"$bool": false}` | — |
| `int` | JSON integer token with `\|n\| <= 2^53 - 1` (`-9007199254740991` to `9007199254740991`) | `{"$int": "<decimal>"}` | Short form must have no fraction, no exponent, and must not be `-0`. Tagged `$int` string must match `^(0\|-?[1-9][0-9]*)$` and supports arbitrary-magnitude integers. |
| `float` | None | `{"$float": <number>}` or `{"$float": "NaN" \| "inf" \| "-inf" \| "-0"}` | IEEE 754 binary64. Numeric `$float` must be finite as binary64 and never `-0`. Narrower formats (e.g., binary32) are representation details, not separate canonical types. All NaNs denote one value; payload bits are not preserved. |
| `string` | JSON string | `{"$string": "..."}` | Must be a sequence of Unicode scalar values. Non-scalar source values (such as unpaired UTF-16 surrogates or surrogate escapes) are not `string` values and must be recorded as extension values. Strings and member names are never Unicode-normalized. |
| `bytes` | None | `{"$bytes": "<base64>"}` | RFC 4648 §4 standard alphabet (`[A-Za-z0-9+/]`), required `=` / `==` padding, and zero unused trailing bits. |
| `list` | JSON array | `{"$list": [...]}` | Elements are recursively encoded canonical values. |
| `map` | None | `{"$map": [[key, value], ...]}` | Keys and values are any canonical values. No two keys in the same map may be equal. Preserves source-observed entry order; whether order affects equality is controlled by migration contract comparison settings (`key_order`). |

### 1.3 Readers, Writers & Canonical Form

- **Readers accept both short and tagged forms; writers emit the canonical form.**
- **Canonical form:** Use the short form wherever one exists and no `native` note is present, serialized per **RFC 8785 (JSON Canonicalization Scheme)**: no whitespace, object members sorted by UTF-16 code units, and ECMAScript number formatting.
- A `native` note is part of the value's canonical text: a noted value produces a different canonical text and digest than the same value without a note, even though comparison ignores `native` notes.
- **Schema vs. conforming reader:** JSON Schema cannot inspect lexical number spelling (`3` vs. `3.0` vs. `-0`), unused base64 bits, or map-key equality. `value.schema.json` validates structure; conforming readers must additionally enforce all lexical, Unicode-scalar, padding-bit, and key-uniqueness rules.

### 1.4 Nesting Floor

Conforming readers must accept JSON nested at least **1024 levels** deep (arrays and objects, counted in the JSON text). Readers may accept deeper inputs and must reject inputs exceeding their limit with an explicit error rather than crashing.

### 1.5 Digests, Canonical Identity & Portable Plain JSON

- **Digest format:** `sha256:` followed by 64 lowercase hexadecimal characters (`^sha256:[0-9a-f]{64}$`).
- **JSON vs. file digests:** A JSON artifact's digest hashes the UTF-8 bytes of its RFC 8785 canonical text (with all value positions in canonical form). A file's digest hashes the raw file bytes.
- **Value positions:** A value position is any member defined to hold a canonical value:
  - A step's `input`
  - Every observation component except `result`
  - `result.ok`
  - Recursively, all map keys and list items within those values. An extension payload is plain JSON, not a value position.
- **Canonical re-emission:** Whenever an implementation hashes, signs, or stores a JSON document, it decodes all values in value positions and re-emits the document with every value in canonical form, serialized per RFC 8785, preserving members outside value positions (envelope fields and `x-` metadata). Implementations must not reject a valid value solely because its submitted form was non-canonical. Stored project objects must equal their canonical text.
- **Portable plain JSON:** Across every JSON document defined by the standard, every number outside value positions or inside an extension payload must have magnitude at most `2^53 - 1` after rounding to the nearest binary64 (ties to even). Integer-typed protocol fields are judged by binary64 value (`0` and `0.0` are equivalent). Every string and object member name must be a sequence of Unicode scalar values.

## 2. Scenarios, Observation Points, Observations & Pool Provenance (ADR-016, ADR-026)

- **Schema:** `urn:ata-protocol:schema:scenario:0` ([scenario.schema.json](../../schemas/scenario.schema.json))

Scenarios, pool entries, and point observations are UTF-8 JSON objects with `schema` set to `urn:ata-protocol:schema:scenario:0` when stand-alone. Embedded records inside another versioned artifact (such as a pool file or baseline set) may omit `schema` and are interpreted as this version.

### 2.1 Naming & Extension Rules

- **Casing:** Member names, error codes, and operation names are `snake_case`. Status, outcome, and kind values, binding names, and extension keys are `kebab-case`. Observation component names such as `args_after` are exempt: they enter `scenario_id`, so renaming one would change every identifier.
- **Digest members:** A member that references another artifact by digest ends in `_digest` (`baseline_digest`, `scenarios_digest`). A bare `digest` is kept where the object describes the digested thing itself: a component identity `{name, version, digest}`, a log head `{seq, digest}`, a contract state `{state, digest}`, and a host revision identity.
- **Standard name pattern:** Action names, observation point names, component names, and producer names match `[a-z0-9][a-z0-9._-]*` over the entire string (no trailing newline).
- **Extension metadata (`x-`):** Objects with fixed fields reject unlisted members except `x-<name>` members (matching `^x-[a-z0-9][a-z0-9._-]*$` over the whole string). `x-` members carry metadata rather than program data and do not affect comparison. Entries in `points` and `observation` maps are declarations and components, not `x-` metadata.

### 2.2 Record Shapes

| Record | Members & Constraints |
| --- | --- |
| **Scenario** | `schema` (stand-alone), `scenario_id` (`sha256:...`), `body`, and optional `provenance`. |
| **Body** | `steps` (nonempty ordered array of steps) and `points` (nonempty map keyed by point name). |
| **Step** | `action` (opaque name) and optional `input` (one canonical value). An omitted `input` is distinct from an explicit `null` value. The kernel never interprets steps; drivers do. A one-step function call is a scenario with one step and one point. |
| **Point declaration** | `after_step` (zero-based JSON safe integer index into `steps`) and `components` (nonempty ordered array of distinct component names). Multiple points may reference the same `after_step`. Only post-step anchors are defined; there are no pre-step or zero-step anchors. |
| **Point observation** | `schema` (stand-alone), `scenario_id`, `point` (naming one declared point in the scenario), and `observation` (map from declared component names to captured values). |
| **Pool entry** | A scenario of a pool file ([protocol.md](protocol.md) §2.1). Its `provenance` is optional; each provenance item has `producer: {name, version, digest}` and `seed` (nonnegative JSON safe integer `<= 2^53 - 1`, or `null` when unseeded, unknown, or withheld). |
| **Embedded scenario** | A scenario inside another versioned document (baseline set or revealed batch): `scenario_id`, `body`, and optional `provenance` (no `schema`). |
| **Revealed batch** | `urn:ata-protocol:schema:revealed-batch:0` ([revealed-batch.schema.json](../../schemas/revealed-batch.schema.json)): immutable object with the sealed scenarios that one gate ran and revealed (ADR-030), over all batches made for it ([verification.md](verification.md) §4.2). Holds `schema`, `unit`, `baseline_digest` (the baseline active at that gate; the batch stays valid when inputs are added to it, [state-and-trust.md](state-and-trust.md) §5.3), and nonempty `entries`, each with `scenario` (embedded scenario), `baseline_kind` (`"reproduced"` or `"observed"`), and nonempty `observations` (embedded point observations). |

### 2.3 Observation Components & `result`

- **Standard component names:** `result`, `args_after`, `stdout`, `stderr`, `exit_code`, `files`, `changed_files`. Additional components use `x-<name>` (`^x-[a-z0-9][a-z0-9._-]*$`).
- All components hold canonical values **except** `result`, which is an object holding **exactly one** of:
  - `ok`: a canonical value, or
  - `error`: an object with required `kind` (`"error"` by default, or `x-<name>` when configured by a manifest or profile for semantic/trap distinctions) and optional string `message` and `native` fields (`absent` is distinct from empty `""`). `native` holds the readable runtime error type or class name; whether `native` and `message` are compared is controlled by the migration contract (§3.1).
- `args_after` records post-step argument state; `stdout` records program output (never driver transport output).
- `stderr` records the program's diagnostic output as `$bytes`, `exit_code` its process exit status as an `int`, and `files` the declared output files it left as a `$map` from each declared relative path (a string) to the file's `$bytes`. `changed_files` holds everything the program added, changed or deleted in its run directory. Their capture rules are defined by the command observation profile (§2.7). Under the HTTP profile, both can hold a JSON file as a decoded value instead of `$bytes` (§2.8).
- An empty capture (such as `""` or `[]`) is a valid value; a missing capture is not. A program error can be observed as `result.error`, whereas a capture or execution infrastructure failure is not a program result.

### 2.4 Scenario Identity & Producer Provenance

- **`scenario_id`:** The `sha256:` digest of the canonical text of `body` alone, including any `x-` extensions inside `body` and preserving array order and canonical map entry order. `schema`, `provenance`, observations, partition assignment, and target identity are **excluded** from `scenario_id`.
- **Record address vs. scenario ID:** A stored scenario or pool entry record's content address hashes the entire canonical record, not just `body`.
- **Kernel requests:** The kernel passes the canonical `body` in execution requests to the runner.
- **One entry per scenario:** A pool refuses a repeated `scenario_id`. An entry may name several producers in its `provenance`; recording keeps what is present. Archive links may be attached to provenance without changing `scenario_id`.
- **Producer identity (`{name, version, digest}`):**
  - `version` is an opaque nonempty string.
  - Manifest-declared components use their component identity ([protocol.md](protocol.md)).
  - Other producers use the origin's name and source or submission revision, hashing the original file bytes for an archive or input file, or the canonical submitted body for inline input. No executable or manifest entry is required.
- Provenance is neither execution proof nor a partition assignment; only the kernel partitions the scenario pool. Revealed sealed scenarios carry their producer provenance inside `embeddedScenario` entries of `revealed-batch:0` (ADR-030).

### 2.5 Validation, Pairing & Evidence Separation

- Conforming readers reject duplicate JSON object members, enforce canonical value lexical and map-key rules, enforce the 1024-level nesting floor, validate schema shape, and recompute `scenario_id` from `body`.
- Execution runners check that `after_step` is in range and capture each declared point after its step and before the next step begins.
- **Stream completeness & pairing:** For each applicable original or target capture stream, the kernel requires **exactly one** usable record per expected `(scenario_id, point)` with **exact** declared components. Missing, repeated, malformed, or unexpected records fail completeness. The kernel pairs records solely by `(scenario_id, point)` and component name—never by step index or arrival order.
- **Evidence separation (ADR-026, ADR-027):** Original observations (baseline), user expectations, and target observations remain three distinct evidence sources and are never merged. A baseline's identity is original-only for that unit's declared `source` (the unit's `source` name, original inputs/revision, `sources.<S>.driver` and its codec/config, the source's `required_commands` and the stdout their checks printed at recording, scenario and point declarations, original observations, and recording provenance)—excluding target, unrelated sources, migration contract, and any whole two-sided manifest. **Reproduced** baselines (re-executable on the original) and **observed** baselines (passively captured, not re-executable; reserved, not produced yet) are kept distinct
 and reported as such.

### 2.6 Function-Call Observation Profile

- **Conformance:** [function-call/cases.json](../../conformance/function-call/cases.json)

A single-call function driver implements this normative profile on top of `scenario:0` and `ata-driver-batch/0` ([protocol.md](protocol.md) §4):

- **Scenario body:** Exactly one step in `steps`, with `action: "call"` and a required `input` holding an ADR-015 `$map` with required string `"fn"`, required list `"args"`, optional `"kwargs"` (`$map` with string keys), and no other keys. Every declared point must have `after_step: 0`.
- **Omitting optional arguments:** The standard profile defines no sentinel value for omitted arguments; omit optional trailing arguments by shortening `args` or pass named arguments in `kwargs`. Any omitted-argument sentinel (such as `$x-rust-anything-undefined` and trailing-argument binding) belongs strictly to its import profile and is not part of this profile.
- **Observation components:**
  - `result`: `{"ok": <value>}` on normal return, or `{"error": {"kind": ..., "native": ..., "message": ...}}` when the callable itself fails/raises. `kind` defaults to `"error"` (drivers or codecs may emit `x-<name>` to distinguish domain or trap categories); `native` is the readable runtime error type or class name when available; `message` is omitted if stringification fails and replaces unpaired UTF-16 surrogates with U+FFFD.
  - `args_after`: canonical list of post-call positional argument values corresponding positionally to `args`, captured after the call whether it returned or raised.
  - `stdout`: `$bytes` of unnormalized UTF-8 bytes written to standard output during the call (`{"$bytes": ""}` when empty).
  - `x-kwargs-after`: optional extension component for languages with keyword arguments, holding a canonical `$map` of post-call keyword argument values (`{"$map": []}` when none). Drivers for languages without keyword arguments need not support `x-kwargs-after`.
- **Scenario failure vs. observed error vs. RPC error:**
  - **Call-wide JSON-RPC `error`:** transport/framing errors, invalid JSON or request envelope, invalid `initialize`/`execute`/`shutdown` params, session-state errors, infrastructure/load failures, or unrecoverable runtime/process crashes.
  - **Per-scenario `failures` entry (`{scenario_id, reason}`, zero observations for that scenario):** malformed scenario body or call input shape, undecodable ADR-015 input or unsupported component, unknown or non-callable `fn` export, pre-call argument-binding failure, or an unrepresentable component value requested by any declared point.
  - **Observed `result.error`:** the callable was invoked and raised/returned a program error. All declared components (`args_after`, `stdout`, `x-kwargs-after`) are still captured and emitted.

### 2.7 Command Observation Profile

- **Conformance:** [command/cases.json](../../conformance/command/cases.json)
- **Source ADRs:** ADR-033, ADR-035

A command driver runs a program once per step and observes it from outside the process. It implements this normative profile on top of `scenario:0` and either `ata-driver-batch/0` or `ata-driver-sequence/0` ([protocol.md](protocol.md) §4); the runner offers the protocol of the manifest's declared `execution`.

- **Scenario body:** One or more steps, each with `action: "run"` and a required `input` holding an ADR-015 `$map` with string keys: required `"args"` (a list of strings), optional `"stdin"` (`$bytes`, empty when omitted), optional `"env"` (a `$map` from variable names to string values), optional `"files"` (a `$map` from portable relative paths to `$bytes`), and no other keys. Points may follow any step. The program and run directory are driver configuration, so scenario inputs carry no host paths.
  - *Informative note on CLI vary marks:* When CLI inputs are submitted with `fixed` or `vary` mark wrappers (`{"fixed": ...}` or `{"vary": ...}` for unified `multiply` input making, [verification.md](verification.md) §4.2), those wrappers are stripped before constructing canonical `action: "run"` `scenario:0` bodies; marks never enter `scenario_id` or driver requests.
- **Per-step input files (`"files"`):** Each key in `"files"` must be a nonempty portable relative path ([protocol.md](protocol.md) §2.4) without `..` segments, with no segment equal to `.git`, `.ata`, or an entry of `ignored_names`, and with no path equal to, containing, or inside another entry of `"files"`. Each value must be `$bytes`. Before the step runs, the driver stages each entry into the run directory (creating parent directories as needed). Staged input files are not counted as program-written in `changed_files` unless the program alters or deletes them. They are cleaned up between scenarios so nothing carries over from one scenario to another. Invalid paths or oversize staged files fail per scenario (`failures` / `failure`).
- **Program:** The driver launches the configured program directly, without a shell, with the step's `args` appended to the configured argument vector. It writes `stdin` to the program and closes it.
- **Run directory:** Each scenario starts in a working directory that holds exactly what `run_files` names, and nothing when it is omitted; before a step runs, any per-step `"files"` entries are staged into it. The programs work on copies: the driver never hands them, or links to, the bound files themselves. The scenario's steps share the directory, so a file one step writes is visible to later steps; nothing carries over between scenarios. A driver may use one copy for several scenarios when it first puts back everything a scenario changed, times and permissions of files included.
- **Path of the run directory:** It differs from run to run, and programs print it, for example in error traces. When `run_files` is set, the driver therefore replaces its absolute path in `stdout`, `stderr`, the content of `files` and `changed_files`, and the text of links in `changed_files` with `/run-directory`, also where the path is written as the system resolves it. Apart from that, the bytes stay as the program wrote them.
- **Environment:** The program starts with an empty environment, then the variables named in `pass_env`, then the configured variables, then the step's `env`; a later one replaces an earlier one of the same name. Nothing else is inherited from the driver or host. The value of a variable in `pass_env` is not part of the evidence, only its name is. A variable name is nonempty and contains no `=` or NUL; no name or value contains NUL.
- **Configuration:** Driver `slots` ([protocol.md](protocol.md) §5.1) hold the profile's settings. Relative paths in them (such as `output_files`) follow the portable path rules of [protocol.md](protocol.md) §2.4 without `..` segments:
  - `program` (required): the nonempty argument vector prefix. Each element is a string passed verbatim, or a binding reference `{"file": "<key>"}` or `{"artifact": "<key>"}` (the same reference form as manifest `command` argv in [protocol.md](protocol.md) §2.4) naming an existing file in `bindings.files` or a prepared artifact in `bindings.artifacts` passed to `initialize`, passed as its absolute path. The first element may instead be `{"run_file": "<path>"}`, a file in the run directory given by its path there; other elements name such files by a plain relative path, since the program starts in the run directory. A string first element is a bare executable name resolved on `PATH` as in [protocol.md](protocol.md) §2.4 and must not contain `/`; a binding reference in first position names the executable directly without `PATH` search (batch files are refused; on Windows it must end in `.exe` or `.com`).
  - `run_files` (optional): an object from a path in the run directory to the binding whose content is copied there before each scenario: `{"original_file": "<key>"}`, `{"shared_file": "<key>"}`, `{"artifact": "<key>"}` or `{"file": "<key>"}`, looked up in the maps of `bindings` ([protocol.md](protocol.md) §2.2). A folder is copied with everything in it except what [protocol.md](protocol.md) §2.1 leaves out. No path may equal, contain or lie inside another one. A symbolic link that leads into the same folder leads into the copy; one that leads outside the project leads to the same place as before.
  - `pass_env` (optional): distinct names of variables that the program receives with the value they have in the driver's environment. One that is not set there stays unset. `ATA_AUTHORITY_DIR` and `XDG_DATA_HOME` are refused, and so is a name that `env` also sets.
  - `env` (optional): an object of string variables set for every step.
  - `output_files` (optional): distinct relative paths in the run directory, in the order `files` reports them.
  - `timeout_seconds` (optional): a positive integer bounding each step's wall-clock time; the driver documents its default.
  - `memory_mb` (optional): a non-negative integer in MiB (with no upper cap beyond a portable plain JSON safe integer, §1.5) bounding the resident memory (working set, rather than virtual address space) of each step's process tree. `0` disables the ceiling; when omitted, the default is `1024`.
  - `observations` (optional): the distinct observation components, from the list below, that the driver declares.
- **Observation components** (each describes the step the point follows):
  - `stdout`, `stderr`: `$bytes` of the bytes the program wrote to that stream (`{"$bytes": ""}` when empty), unnormalized except for the path of the run directory.
  - `exit_code`: the exit status as an `int`: the POSIX exit status, or the Windows exit code as an unsigned 32-bit integer.
  - `files`: a `$map` from each declared output path that is a regular file after the step, in declaration order, to its `$bytes`. A declared path that does not exist is omitted, so `{"$map": []}` records that the program wrote none.
  - `changed_files`: everything in the run directory that differs from the start of the scenario, whichever step changed it. It needs no declared paths, so a file that only one of the two programs writes is a difference. It is captured only at points that declare it. The value is a `$map` from paths to what is there after the step, and `{"$map": []}` when nothing differs. A path is relative to the run directory with `/` between its names, and the entries are in the order of the UTF-8 bytes of their paths:

    | At the path after the step | Value |
    | --- | --- |
    | A file that is new or holds other bytes than at the start | Its whole content as `$bytes` |
    | A symbolic link that is new or leads elsewhere | `{"$map": [["link", "<text of the link>"]]}`; it is not followed |
    | A folder without entries, where no such folder was at the start | `{"$map": [["folder", true]]}` |
    | Nothing, where a file, a link or a folder without entries was at the start | `null` |

    - A folder with entries has no entry of its own. When it is deleted, each file, link and empty folder in it is `null`.
    - A file written again with the same bytes is no change, and neither is a link made again that leads to the same place. Times and permissions are not reported.
    - Each side is compared with its own start. The value does not say whether a file is new or changed: the two sides may start with different files.
    - Entries at any depth named `.git`, `.ata` or as in the `ignored_names` of `bindings` are left out, also when `run_files` puts them there, and do not count when deciding whether a folder is empty.
    - What a program changes outside the run directory is not seen.
    - A contract rule selects one path, for example `done:$.changed_files{"logs/app.log"}` (§3.3). It applies when at least one side has the entry, and an exclusion then covers both sides. A rule for a folder does not cover the files in it.
- **Scenario failure vs. RPC error:**
  - **Per-scenario `failures` entry** (`failure` under `ata-driver-sequence/0`): a step or input outside this profile (including invalid or oversize per-step `files` entries), a component outside this profile, a step that exceeds its timeout or resident memory limit, a program that ends without an exit status (for example, terminated by a POSIX signal), a declared output path that exists but is not a regular file, a capture exceeding a documented driver bound (for `changed_files`, the bound is on the content of all changed files together), or a program named by `run_file` that an earlier step of the scenario removed or broke. With `changed_files`, also a change that cannot be reported: a path or the text of a link that is not UTF-8, something new that is neither a file, a folder nor a link, or a file or folder that the driver cannot read.
  - **Call-wide JSON-RPC `error`:** invalid `initialize` parameters or slots (including a program that cannot be resolved), a run directory that cannot be created, or a program that cannot be started.

### 2.8 HTTP Service Files

- **Source ADRs:** ADR-033, ADR-035

An HTTP driver (`ata driver http-sequence`) observes the files of a service as the command profile observes those of a program. The slots `run_files`, `output_files` and `memory_mb`, the components `files` and `changed_files`, their isolation between scenarios and their failures are those of §2.7. Only this differs:

- **Run directory only with `run_files`:** Without it there is none, and the app runs in its own folder. `run_files` may be `{}`. `output_files`, `files` and `changed_files` without `run_files` are refused at `initialize`.
- **App:** With `run_files`, the app's working directory is the run directory, and the slot `app` may also be `{"run_file": "<path>"}`, an entry file in it.
- **Memory limit:** `memory_mb` applies whether or not `run_files` is set, and bounds the resident memory of the service's process tree across the scenario rather than a single step's process tree; exceeding it is a per-scenario failure.
- **Capture:** `files` and `changed_files` are captured only at points that declare them, after the whole response has arrived and while the service still runs. The driver does not wait for a write that the service makes later.
- **Path of the run directory:** With `run_files`, it is also shown as `/run-directory` in the response body and in observed header values.
- **JSON files:** Content of `files` and `changed_files` that is valid UTF-8 JSON with an object or array at the top level is a structured ADR-015 value, decoded as a JSON response body is. Duplicate keys or too deep nesting count as not JSON. An object of exactly the form `{"link": <string>}` or `{"folder": true}` also stays `$bytes`, so no file can be taken for a link or a folder. All other content, a top-level scalar or `null` included, stays `$bytes`, so no file can be taken for a deletion. Whitespace and the spelling of numbers in a decoded file are therefore not compared. A contract rule can select inside it, for example `done:$.changed_files{"db.json"}{"updated_at"}`.

## 3. Migration Contracts & Path Selectors (ADR-027, ADR-020)

- **Schema:** `urn:ata-protocol:schema:contract:1` ([contract.schema.json](../../schemas/contract.schema.json))
- **Conformance:** [selector/cases.json](../../conformance/selector/cases.json)

A **migration contract** is one user-approved, signed, immutable, versioned document per migration unit. Manifests may declare combination defaults and agents or custom workflows may propose contract changes, but **only the user approves**, through the local decision channel or in advance by a decision mode ([state-and-trust.md](state-and-trust.md) §6.4). The verification gate binds the contract's canonical digest; any change invalidates prior verdicts, loosening changes are presented as diffs, and broad rules trigger warnings.

### 3.1 Contract Document Structure

| Member | Type & Semantics |
| --- | --- |
| `schema` | `"urn:ata-protocol:schema:contract:1"` |
| `unit` | Nonempty string identifying the enrolled/gated unit; must equal the proposal unit and gated unit. |
| `revision` | Positive JSON safe integer (`1..9007199254740991`). |
| `compare` | Object with required booleans `key_order` (whether relative order of paired map entries matters) and `messages` (whether `result.error.message` is compared), plus optional boolean `error_native` (whether `result.error.native` is compared; defaults to `true` when omitted). |
| `rules` | Map keyed by stable rule IDs matching `[a-z0-9][a-z0-9._-]*` over the whole string. Entries are rule objects, not `x-` metadata. |
| `new_requirement_scenarios` | Optional array of baseline-free scenarios (`scenario:0` records) that `new-requirement` rules may select. |
| `x-<name>` | Optional opaque metadata on the contract root, `compare`, `rule`, or `selector`. Included in the canonical contract digest, but carries no policy meaning. |

When no approved contract is active in trusted history for a unit, the only rules are the manifest's scenario-less `may_differ` rules for that unit's `(unit.source, session.target)` combination (every other observation point is `preserve`, and nothing is excluded), which a contract replaces. Comparison then uses the manifest's `targets.<R>.sources.<S>.compare` if declared for that unit's `(unit.source, session.target)` combination ([protocol.md](protocol.md) §2.1), or the all-exact default (`key_order: true`, `messages: true`, `error_native: true`) otherwise. An approved unit contract replaces the manifest's combination `compare`. This default does not apply when a contract exists in unauthenticated history or fails verification ([verification.md](verification.md), [state-and-trust.md](state-and-trust.md)).

### 3.2 Contract Categories

Six categories govern verification outcomes and remain distinct in every evidence report:

| Category | Explicit Rule? | Selector & `expected` Constraints | Mechanism & Report Status |
| --- | --- | --- | --- |
| `preserve` | Implicit default | Not written as a rule `category` | Compares the remaining behavior against the baseline. Reports `match` or `mismatch`. |
| `may-differ` | Yes | `selector.path` must be strictly below point root (cannot be `<point>:$`); `selector.scenario` optional; `expected` forbidden. | Permits differences from the baseline at the selected subtree. Reports `differs-as-allowed`, or `match` under `may-differ` if equal (never counted as verified preservation). |
| `match-type` | Yes | `selector.path` must select an ADR-015 value: not the point root, not `.result`, not `.result.error` or below; `selector.scenario` optional; `expected` forbidden. | Permits another value of the same type at the selected path ([verification.md](verification.md) §3.4). Reports `differs-as-allowed`, `match` if equal, or `mismatch` if the type differs or only one side has a value. |
| `excluded` | Yes | `selector.path` may be point root or subtree; `selector.scenario` optional; `expected` forbidden. | Excludes the selected path or observation from the verdict; listed separately as `excluded`, with what differs there, and not counted as verified. |
| `must-change` | Yes | `selector.scenario` required (exact `sha256:...` ID with a baseline); `expected` observation required. | Compares the target at `selector.path` against `expected` (baseline subtree may be absent). Reports `meets-new-expectation` or `mismatch`. Differing from the baseline alone does not pass; the kernel warns if `expected` compares equal to the baseline. |
| `new-requirement` | Yes | `selector.scenario` required (exact `sha256:...` ID without a baseline); `selector.path` must be point root (`<point>:$`); `expected` observation required. | Asserts the entire observation for a baseline-free scenario. Reports `meets-requirement` or `mismatch`. A baseline-free scenario needs at least one `new-requirement`, and every one of its points requires a root `new-requirement` or a root `excluded`. |

Additional normative rules:

- Each `rule` has `{category, selector, expected?}`. `selector` has `{path, scenario?}` (plus optional `x-` metadata).
- An expectation never replaces or deletes the baseline. Original observation, user expectation, and target observation stay separate.
- Direct `.message` selectors are invalid when `compare.messages` is `false`; direct `.native` selectors are invalid when `compare.error_native` is `false`.
- An asserted `selector.path` must resolve inside `expected`. For a root expectation, `expected` must contain exactly the point's declared components; for a subtree expectation, sibling members carried to reach the subtree are not assertions.
- Rules apply only at or below their selected path: ignoring an element does not waive a length mismatch on its parent list, and overriding a child does not waive a type or order mismatch on its parent.
- Overlapping rules and selectors that cannot resolve uniquely are rejected.

### 3.3 Path Selector Syntax (`<point>:<path>`)

Contract selectors and kernel comparison diagnostics share one whole-string path syntax:

```text
<point>:<path>
```

Grammar and segment rules:

1. **Point root:** Every selector starts with `<point>:$`, where `<point>` matches `[a-z0-9][a-z0-9._-]*`.
2. **Component segment:** Optional `.<component>` selects a declared component (`result`, `args_after`, `stdout`, `stderr`, `exit_code`, `files`, `changed_files`, or an `x-...` component name). An `x-` component name is read whole, including dots, up to `[`, `{`, or end-of-string.
3. **Result branch segments:** Under `.result`, `.ok` or `.error` selects the branch; `.kind`, `.native`, or `.message` may follow `.error`.
4. **Value traversal segments:** Within a canonical value, only two segment forms are allowed:
   - `[n]` — zero-based list index in canonical decimal (`0` or `[1-9][0-9]*`, no leading zeros, no exponent) with `0 <= n <= 2^53 - 1`. Larger indices are malformed selectors.
   - `{<canonical key>}` — map entry addressed by the **note-free RFC 8785 canonical JSON text** of an ADR-015 key (for example, `after-call:$.result.ok{"k"}` or `done:$.args_after{{"$map":[["}",true]]}}[0]`). The key must be parsed as JSON rather than scanned to the first `}`.
5. **Forbidden targets:** Selectors cannot address value-level `native` notes or opaque members inside `$x-<name>` extension payloads.
6. **Whole-string semantic parsing:** Schema regular expressions (`contract.schema.json`) serve only as a first filter. Implementations must use one whole-string semantic parser (rejecting trailing newlines, noncanonical keys, malformed segments, out-of-range indices, and trailing characters) and match parsed segments rather than string prefixes.

Full comparison semantics, conflict/resolution edge cases, and diagnostic ordering are defined in [verification.md](verification.md).
