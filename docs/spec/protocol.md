# ATA Manifest, Driver, and Agent Protocol

- **Status:** Accepted
- **Source ADRs:** ADR-002, ADR-018, ADR-025, ADR-030, ADR-033, ADR-034, ADR-035, ADR-036

This specification defines how migration manifests, operations, drivers, checkers, and agent clients integrate with ATA. The shared manifest format (`ata-manifest.json`), wire protocols, evidence binding rules, and agent tools are open-standard contracts; shipped runtime defaults, shortcuts, and templates are implementation capabilities addressed by command or path, never by names built into a single runtime.

---

## 1. Architecture and Transports (ADR-002, ADR-025)

A migration manifest (`ata-manifest.json`) defines one migration's recipe and its bound components, not a single process. Its components (`operation`, `driver`, `checker`) may be separate programs written in any language on any platform; ATA executes only the commands explicitly referenced by the trusted manifest.

| Channel | Transport | Purpose |
| --- | --- | --- |
| Manifest operations | One-shot JSON over stdin/stdout | Discovery, preparation, and checker invocations. Requires no JSON-RPC server or SDK. |
| Driver connection | JSON-RPC 2.0 over UTF-8 NDJSON (stdin/stdout) | Persistent per-side session maintained by the runner for scenario execution (`batch` or `sequence`). This is runner–driver traffic, not kernel-to-component traffic. |
| Agent front-end | MCP (Model Context Protocol) | Gives AI agents the daily commands as seven tools, none of which decides anything (Section 6). Workflows may also call the public kernel and runtime APIs directly. |

### 1.1 Extension Points

This section is informative: it indexes, for manifest and component authors, where a migration may use a built-in default or bring its own program. The sections it links are normative.

| Point | Built in | Bring your own | Contract |
| --- | --- | --- | --- |
| Units | `ata operation discover`: the units of `scenario_pools` (with their sources) | `discover` command | §2.1, §3.3 |
| Target build | `ata operation prepare`, configured by `slots.build`, `slots.env`, `slots.artifacts` and `slots.target_artifact` | `prepare` command per target | §2.1, §3.3 |
| Execution, each side | `ata driver command` (one program per scenario step, [Data Model](data-model.md#27-command-observation-profile)) and `ata driver http-sequence` (stateful HTTP services) | driver in any language, `batch` or `sequence` | §4 |
| Value conversion inside a driver | the driver's default codec | `value_codec` slot | §5.1 |
| Scenarios | scenario bodies given to `ata start --inputs` or `ata add`, unified `multiply` input making via `ata fuzzer default` (makes sealed inputs in the final check, [Verification](verification.md) §4.2, ADR-030), and input capture via `ata add --record` ([Verification](verification.md) §4.7) | custom generators registered with `ata add "<cmd>" --as generator` ([Verification](verification.md) §4.2) or any producer that writes a scenario pool (ADR-026) | §2.1 |
| Comparison | exact; per-unit differences only through a user-approved contract | `targets.<R>.sources.<S>.compare` and `may_differ` per source × target combination (`key_order`, `messages`, `error_native`, scenario-less non-root `may_differ` rules) and driver-reported error kinds (`x-` names) | §2.1, [Verification](verification.md), [Data Model](data-model.md) |
| Additional checks | — | `targets.<R>.checkers` (non-optional activated at `ata start`, `optional: true` in `--strict` mode) and `targets.<R>.policy` / `targets.<R>.sources.<S>.policy` defaults, overridable per unit via gate policy | §2.1, [Verification](verification.md) |
| Advice for the agent | — | `note` in the manifest | §2.1 |
| Agent connection | `ata-mcp` | any agent or custom workflow over MCP, the `ata` CLI or the kernel API | §6 |

Fixed by ATA, never replaceable by a manifest: the runner (§4.1), the hidden partition of scenarios, comparison and contract approval, the gate, and the evidence and history ([State and Trust](state-and-trust.md)).

`x-` members, `x-` execution shapes included, are experimental (§2.3).

---

## 2. Manifest (ADR-018, ADR-025, ADR-036)

The host uses a manifest (`ata-manifest.json`) selected explicitly at `ata start`: either unified `--manifest <path-or-name>` or two commands (`--old`, `--new`), from which it writes a manifest that runs both programs with the default operations and the command driver ([Data Model](data-model.md) §2.7). The two forms are mutually exclusive.

- **Unified `--manifest <path-or-name>` resolution:** `<path-or-name>` is resolved as a project-relative manifest path if it contains `/` or `\`, ends with `.json`, or names an existing project-relative file; otherwise it is treated as a shared manifest name resolved via `ATA_MANIFEST_PATH` or `~/.config/ata/manifests/<name>/ata-manifest.json`.
- A manifest generated from `--old` / `--new` is an ordinary one, follows every rule of this section, and names only folders that the commands or the caller name: when they do not tell the folders of the two programs apart, `ata start` stops and asks.
- The host must not automatically discover or execute manifests found inside a checkout and must execute only explicitly referenced commands.

By default at `ata start`, the host snapshots the manifest and every file it references into `.ata/objects/` (storing raw file blobs and a canonical `urn:ata-protocol:schema:manifest-snapshot:0` descriptor, recorded by a signed `snapshot` event in `.ata/log.jsonl`) and runs operations, drivers, and checkers from that kernel-owned snapshot. `ata start` activates the selected target's non-optional checkers and manifest-declared defaults (comparison settings, `may_differ` rules, and policy defaults) and prints a transparent zero-prompt summary of everything activated; per-unit `propose` / `decide` remains the override path. Passing `--no-snapshot` at `ata start` opts out and runs live files directly. Replacing the snapshot after `ata start` requires the `ata snapshot` command, which only the user can run, in a terminal (never exposed by `ata-mcp`), except that `ata start --again` may update a manifest that `ata start` generated from two commands and replace its snapshot ([State and Trust](state-and-trust.md) §8).

### 2.1 Top-Level Members

| Member | Meaning |
| --- | --- |
| `schema` | Must be `"urn:ata-protocol:schema:manifest:0"`. |
| `name` | Manifest name matching `^[a-z0-9][a-z0-9._-]*$`. |
| `version` | Opaque nonempty version string. The canonical manifest digest pins the composition. |
| `note` | Optional string of at most 1000 characters (Unicode code points) for the agent that works on the migration, for example how to run the project's own tests. `ata` shows it as text from the manifest (below). |
| `operations` | Required `discover`; no other members, `x-` names included. Each entry declares its composition `mode`, how it runs, and optional `slots` (Section 3.2). `prepare` belongs to each target (below). A manifest that declares `context`, an operation of earlier drafts, is refused with a message that names `note`. |
| `sources` | Required map from each source name the manifest declares to that source's section (below); at least one entry. |
| `targets` | Required map from each target name the manifest declares to that target's section (below); at least one entry. |
| `original_files` | Optional map from binding names to project-relative paths of the original source files and folders that make up the baseline revision. The target never receives them. |
| `shared_files` | Optional map from binding names to project-relative paths of files and folders that both the original and the target need, such as data or installed packages. They enter the baseline revision and target evidence. |
| `ignored_names` | Optional array of distinct file or folder names, such as `__pycache__`, left out of every bound folder (below). |
| `files`, `lock_files` | Maps from binding names to paths, shared by every target. Name all execution- or evidence-affecting files: executable implementations, scripts, active extensions and their dependencies, scenario inputs, policy and contract files, and the manifest's ecosystem lock files. |
| `scenario_pools` | Required map from unit identifiers to either a bare `files` binding name (valid only when `sources` declares exactly one source) or `{"pool": "<files key>", "source": "<declared source>"}`. A unit that `discover` returns must have a pool here. |

**Note:** `note` is advice, not a setting: nothing in ATA depends on what it says. `ata` marks it as text from the manifest, so that it is not taken for a message of ATA, and escapes control characters. It is bound like the rest of the manifest, so a changed note counts as a changed manifest. A manifest that `ata start` generated may carry a note too, and `ata start --again` keeps it.

**Project files:** `original_files` and `shared_files` name files and folders of the project, not of the manifest:

- Paths are portable relative paths without `..` segments (Section 2.4), resolved in the project checkout. A manifest snapshot does not hold them; evidence binds their content by digest (Section 5.3), so a change makes the evidence that depends on it invalid but ATA cannot restore the former content.
- A path in one of the two maps must not equal, contain or lie inside a path of the other, since the target would then receive original files. It must not contain or lie inside the target workspace. The host refuses such a manifest at `ata start` and before use.
- A bound folder means everything in it, except entries at any depth named `.git`, `.ata` or as in `ignored_names`. What is left out is not bound, so whoever hands the folder to a program must leave it out as well. The command driver does not report changes to such entries either ([Data Model](data-model.md) §2.7). Each name in `ignored_names` is one nonempty path segment without `/`, `\`, `:` or NUL, and is neither `.` nor `..`.
- A bound folder may hold files, folders and symbolic links. The host refuses any other kind of entry, a name that is not UTF-8, a link that leads to a place in the project outside the bound folder, because that place would not be bound, a link that leaves the bound folder by a relative path, because it would lead elsewhere in a copy, and a link with an absolute path that leads into the project (even inside the same bound folder), because it would lead back to the real project from a copy. A link with an absolute path to a place outside the project is allowed, such as the interpreter of a Python environment; only the text of the link is bound.


**Sources:** a source section holds what one source runtime needs: `driver`, a required driver entry with `name` and `execution` (`batch`, `sequence`, or an `x-` shape supported by the runner and driver) and optional `env` (Section 2.2) in addition to the shared component entry fields, which executes scenarios on the original; and optional `required_commands`, the source runtime's prerequisites (below). A source name matches the name pattern (Section 2.3) and is chosen by the manifest; ATA never interprets it. A manifest declares one or more sources, and each unit selects one declared source whose driver records and reproduces its baseline.

**Targets:** the top level holds what does not depend on the target, which is also all a baseline binds (Section 5.3); each `targets` entry holds what one target needs. A target name matches the name pattern (Section 2.3) and is chosen by the manifest; ATA never interprets it. A target section has these members:

| Member | Meaning |
| --- | --- |
| `prepare` | Required operation entry (Section 3.2) that builds this target. |
| `driver` | Required driver entry, as for a source, that executes scenarios on this target. |
| `checkers` | Optional map of named component entries for additional checks on this target. Each checker entry may additionally declare optional `kind` (`"differential"`, `"independence"`, or `x-<name>`, defaulting to `x-<checker-name>`), `optional` (boolean, defaulting to `false`; `optional: true` checkers run only in `--strict` mode or when explicitly added via `set-policy`), `scenarios` (`"selection"` or a non-empty array of unique `scenario_id` digests, defaulting to `"selection"`), and `bound` (array of unique binding keys, defaulting to the checker's declared `inputs` plus `"target-artifact"`; this default `"target-artifact"` is left out when `prepare` designates no `target_artifact`, while a `bound` that names it requires one). Non-optional checkers are activated at `ata start` and locked by the session's manifest snapshot. A checker cannot select scenarios, approve decisions, or issue verdicts. |
| `files`, `lock_files` | Optional maps from binding names to paths, bound only for this target. |
| `required_commands` | Optional prerequisites of this target's commands (below). |
| `policy` | Optional gate policy defaults for this target (`hidden_count`, `sealed.{batch_size, strict_batch_size}`, `copy_scan.{enabled, ignore}`; the `sealed` numbers are minimums per batch, [Verification](verification.md) §6.1), activated at `ata start` and overridden by combination-level `sources.<S>.policy` or an approved per-unit `policy:1`. |
| `sources` | Optional map from a declared source name to the section of that source × target combination, listing the sources this target accepts; omitted, it accepts every declared source. A key that names no declared source is refused, an empty map is refused, and `ata start` refuses a target that accepts none of the declared sources (or refuses `--source S` when the target does not accept `S`). Units whose source is not accepted by the session's target or `--source` pin remain visible with status `not-supported` and are never recorded or gated. A combination section may carry optional `compare` (same shape as `contract:1`'s `compare`: required `key_order` and `messages`, optional `error_native` defaulting to `true`), optional `may_differ` (map from rule IDs to scenario-less non-root `<point>:<path>` selectors only — never `match-type`, `excluded`, `must-change`, or `new-requirement`), and optional `policy` (same shape as target-level `policy`, overriding it for this pair) for units of that `(unit.source, session.target)` combination when no approved unit contract or policy overrides them. Target evidence binds them through the session's manifest view (Section 5.3). |

- **Visible bindings:** an entry of a target section may name the top-level bindings and its own section's, never another target's. Top-level entries (`discover`, every source's `driver`, `scenario_pools`) name top-level bindings only.
- **No overlap:** a section's binding keys must not repeat a top-level key, and no member appears at both levels, so a section neither inherits nor overrides a top-level entry. Different targets may use the same key.
- **Sharing between targets:** a file two targets use is bound at the top level. An entry two targets use (a driver, a checker, a `prepare`) is repeated in each section; over the same files it has the same component identity (Section 5.3), so a checker pinned in one target's session is the same checker in another's.

**Required commands:** a side's runtime prerequisites, such as the interpreter, compiler or transformer its commands run (`python3`, `cargo`, `c2rust`). The interpreter or toolchain a side runs under shapes what it observes, so each side checks and records its own. `required_commands` is a map from prerequisite names (Section 2.3) to entries with a required `check` and at most one kind of rule: an exact `identity`, or a `version` range and/or a `pattern`:

- `check` is an argument vector of strings whose executable is a bare name (Section 2.4), never a path, a binding reference or `ata`: bound files and the host are already bound by digest (Section 5.3).
- The check passes when its executable resolves, it exits successfully, its stdout is valid UTF-8, and its recorded stdout (below) satisfies the entry's rule. A missing executable, an unresolvable shim (a batch file, an App Execution Alias), a failed exit, invalid UTF-8 or an unsatisfied rule fails the check, and the host launches none of that side's commands. Only stdout counts: a tool that reports its version on stderr (`java -version`) needs a check argv that prints to stdout (`java --version`).
- **Rules:** an entry with no rule passes on the conditions above alone.
  - `identity` must equal the recorded stdout exactly. It cannot be combined with `version` or `pattern`.
  - `pattern` is a regular expression in the syntax of the Rust `regex` crate 1.x (RE2 family: no backreferences or lookaround; `\d`, `\s`, `\w` and `\b` are Unicode-aware), searched unanchored in the recorded stdout with every CRLF read as LF; the check fails when it does not match. Use `(?m)` for line anchors. A manifest with an empty or invalid `pattern` is refused.
  - `version` is a range: one or more comparators separated by single spaces, each an operator `>=`, `>`, `<=`, `<` or `=` directly followed by a version `N(.N)*` of decimal digits, such as `">=3.11"` or `">=20 <23"`. Every comparator must hold. The checked version is the text of the named group `version` when `pattern` declares one; a `version` group that does not take part in the match, or whose text is not such a version, fails the check. Without such a group it is the first match of `[0-9]+(\.[0-9]+)+` (ASCII digits) in the recorded stdout; no version fails the check. Versions compare numerically component by component, a missing component counting as `0`, so `3.11` equals `3.11.0` and `v24.20.0`, `go1.26.12`, `17.0.21.1` and `13.3.0-6ubuntu2` yield `24.20.0`, `1.26.12`, `17.0.21.1` and `13.3.0`. A manifest with an invalid range is refused.
- A side's checks run only when that side runs: `sources.<S>.required_commands` before the source driver records or reproduces a baseline or makes sealed inputs ([Verification](verification.md) §4.2) for a unit of source `S`, and the session target's `required_commands` before its `prepare`, driver or checkers run. The host runs each check once per collection, before the side's first launch, and resolves its executable on the side's driver search path: the `PATH` of the driver's `env` (Section 2.2) when it declares one, otherwise the host's `PATH`. Every manifest `command` of that side the host launches (the source driver; the target's `prepare`, driver and checkers) whose executable is the same bare name then launches that resolved path for the rest of the collection, so the check and the calls after it use the same executable. Argument vectors a launched process resolves itself, such as the default `prepare`'s `slots.build` or the command driver's `slots.program`, follow their own search path rules (Section 3.3, [Data Model](data-model.md) §2.7) and carry no same-executable guarantee.
- The host records each check's actual stdout, with at most one final LF or CRLF removed, as that side's evidence (Section 5.3), whatever rule the entry declares. The resolved path is machine-specific and enters no digest or revision.

**Scenario pool files:** UTF-8 JSON Lines, one scenario record `{scenario_id, body}` ([Data Model](data-model.md) §2.2) per LF-separated line (a final LF is optional), with distinct `scenario_id`s. An empty file is a pool without records: its unit is discovered, but nothing is recorded until the first input is added ([State and Trust](state-and-trust.md) §5.3). Readers recompute each `scenario_id` from its `body`. Any producer may write a pool (ADR-026). Authors need not compute ids: `ata start --manifest M --workspace W --inputs FILE` and `ata add FILE` take scenario bodies, one per line with `steps` and `points` (values in the ADR-015 short or tagged form), compute the `scenario_id`s and refuse invalid bodies or values. Neither writes a pool file; the recorded inputs are held by the baseline ([State and Trust](state-and-trust.md) §5.3).

### 2.2 Component Entries and Bindings

A manifest author composes three kinds of parts: the manifest and its operations, its drivers, and optional checkers. A value codec is driver-internal configuration selected through a driver slot (§5.1), not a component. Scenario production is open to any producer (ADR-026) and needs no manifest component.

Component entries (a source's `driver`, and a target's `driver` and `checkers` entries) carry `version`, `command`, `files`, optional `inputs`, and optional `slots`:

- `files` lists implementation binding keys from the `files` visible to the entry (Section 2.1). It may be empty only for a host command (Section 2.4), whose implementation is the host.
- `inputs` lists keys from the visible `files` and `lock_files` and from prepared `artifacts`, defaulting each list to empty. A driver's `inputs` may also list keys of `shared_files` and, in a source's driver only, of `original_files`. A checker's `inputs.artifacts` must resolve to regular files, not folders (its `bound` map may still bind `prepared.<key>` and `shared.<key>` folder digests).
- `command` is an argument vector (Section 2.4). Instead of spelling a path, an element may reference a binding of the component: `{"file": "<key>"}` names one of its `files` or input `files`, and `{"artifact": "<key>"}` one of its input `artifacts`. Each `{"file": "<key>"}` or `{"artifact": "<key>"}` reference must resolve to a regular file, not a folder. Only the target driver may reference an artifact: originals are recorded from source, and a checker's pinned identity would not cover an executable the session builds. The declared entry then contains no paths (Section 5.3).
- The host passes the implementation files and declared inputs as `bindings`: separate `files`, `lock_files`, and `artifacts` maps from local keys to resolved absolute paths. A driver that declares `original_files` or `shared_files` inputs also receives a map of the same name for each kind it declares. Every driver receives the array `ignored_names` when the manifest declares names there, so that both sides leave out the same entries. A driver that can receive a folder (one of these, or an artifact that is a folder) receives it also when there are none, as an empty array. Any other driver receives exactly the three maps.
- The host passes `slots` (or `{}` if omitted) unchanged.

**Driver environment:** a driver entry (`sources.<S>.driver` or `targets.<R>.driver`) may also declare `env`, an object of string variables for the driver's execution environment. Its names and values follow the rules of the default `prepare`'s `slots.env` (Section 3.3), and the host refuses a manifest that breaks any rule below:

- A variable name must be nonempty and contain no `=` or NUL; a value must contain no NUL. Values pass verbatim: the host expands no variables and rewrites no paths, so a relative path in a value resolves against the driver's working directory, the manifest directory (Section 2.4).
- Two names that differ only in ASCII letter case are refused on every platform, because Windows treats them as one variable and one manifest serves every platform (Section 2.4). On Windows the host also refuses names the platform's environment treats as the same variable.
- `env` cannot name `ATA_AUTHORITY_DIR` or `XDG_DATA_HOME` (compared ignoring ASCII case). The host removes both from every child environment ([State and Trust](state-and-trust.md)), so a driver never learns the local authority location; a manifest naming either is refused rather than silently overridden.
- The host launches the driver with its own environment minus those two variables, overlaid with `env`. The side's `required_commands` checks (Section 2.1) run in the same environment.
- `PATH` in `env` (matched ignoring ASCII case on Windows) replaces the host's `PATH` as the side's driver search path: the driver's bare executable and the side's `required_commands` checks resolve on it (Section 2.4).
- `env` is part of the driver entry as declared, so it is bound in that side's revision (Section 5.3): changing a source driver's `env` makes the baselines of that source stale, and changing the target driver's `env` invalidates that target's evidence.

### 2.3 Naming, Envelopes, and Value Encoding

- Manifest, component, slot, and binding names must match the whole pattern `^[a-z0-9][a-z0-9._-]*$`.
- Versioned object envelopes permit `x-` extension members using the same name pattern after `x-` (`^x-[a-z0-9][a-z0-9._-]*$`). Named maps (such as `files`, `sources`, `targets` or a target's `checkers`) contain entries, not extension metadata. Extensions confer no authority.
- `x-` marks an experimental extension: there is no compatibility promise, and other implementations may ignore it. A member that the kernel or the shipped workflow depends on cannot stay `x-`; it is either promoted to a first-class name or removed. Manifest-specific additions use the manifest's own namespaces (driver `slots`, checker names), not `x-`. The driver's former `x-env` was promoted this way to the standard `env` member (Section 2.2).
- Program data uses the canonical value encoding defined in ADR-015, not plain configuration JSON.
- Readers must reject duplicate JSON object members and must support the ADR-015 nesting depth floor inside envelopes.

### 2.4 Portable Paths, Process Launch, and Line Endings

- **Direct execution:** Launch every argument vector directly without a shell or string interpolation. Run manifest commands with the manifest directory as their working directory. When manifest snapshotting is active (the default), the host materializes the active snapshot from `.ata/objects/` into a kernel-owned directory and runs manifest operations, drivers, and checkers from that snapshot rather than from live checkout or shared manifest files; `original_files`, `shared_files` and `session.workspace` still resolve in the project checkout.
- **Portable relative paths:** Paths in manifest `files` and `lock_files`, in command arguments that name bound files, in `prepare` artifacts (including the default `prepare`'s `slots.artifacts`), and any paths read from `slots` must be relative paths whose segments are nonempty, separated by a single `/`, and contain no `\`, `:` or NUL; no segment may be `.`, except that a `prepare` artifact may be exactly `.` (Section 3.3).
  - `..` segments are allowed **only** in manifest paths and resolve lexically against the manifest directory.
  - Paths returned in operation replies must contain no `..` segments and must stay within their base directory.
  - Readers must reject any other path spelling.
- **Executable resolution:** A command's executable (argv element 0) is treated as a path if and only if it contains `/`; otherwise it is a bare name searched only in the absolute entries of the session's `PATH` for a directly executable file (on Windows, `.exe` or `.com`). Batch files must not be launched. All remaining arguments pass verbatim. File paths in commands or `slots` must refer to bound files, except the default `prepare`'s workspace-relative build arguments and `artifacts` (Section 3.3).
- **Binding references:** An argv element that is an object is a binding reference with exactly one member, `file` or `artifact`, whose value is a binding name; readers reject any other object. The host passes the resolved absolute path of the named binding: `{"file": key}` stands for the bound file exactly as its manifest path would, and `{"artifact": key}` for the prepared artifact resolved in the workspace after `prepare`. An operation's command may reference any `files` key visible to it (Section 2.1); a component's command only what Section 2.2 allows. A reference in executable position is launched directly, never searched on `PATH`: a batch file is refused, and on Windows the resolved path must end in `.exe` or `.com`, so `prepare` returns the artifact path with the platform's suffix while the manifest names only the key.
- **Host commands:** An executable that is exactly `ata` names the ATA host, never a `PATH` entry: the host launches the `ata` executable of its own installation (in the reference host, the `ata` next to the running `ata` or `ata-mcp`) with the remaining arguments. Host subcommands provide the shipped language-neutral components (such as `ata driver command`, `ata driver http-sequence`, and `ata fuzzer default` running the unified `multiply` input maker, ADR-030) and the `default` operations (Section 3.2), so a manifest binds no file for them; evidence binds the host identity instead (Section 5.3). A host refuses a host command it cannot resolve.
- **Host-sent absolute paths:** Absolute paths sent by the host (`root`, `workspace`, `bindings`) are native paths encoded as UTF-8. Components treat them as opaque strings, and a host must refuse any path it cannot encode as UTF-8.
- **Dependencies:** The manifest's components manage their own environment and dependencies using their own package manager and lock files. ATA resolves nothing and installs nothing. Prerequisite checks (`required_commands`, Section 2.1) verify command availability and, when declared, its reported identity; they do not verify file integrity.
- **Line endings:** Manifests and wire messages carry no host-specific path or line-ending convention, so a single manifest serves every platform. Bound files are hashed as raw bytes: a checkout that converts line endings binds a different revision, so projects must fix the line endings of bound files (for example, via `.gitattributes`).
- **Symbolic links:** A bound path may pass through or end in a symbolic link. The host resolves the manifest path lexically, passes that path, and hashes the bytes the link resolves to, so a linked file binds like a copy of it; a dangling link is a missing file. A checkout without symbolic link support (common on Windows) stores the link text as a plain file, which binds different bytes and fails explicitly.

---

## 3. Manifest Operations (ADR-018, ADR-025)

An operation belongs to the protocol only when something outside the manifest must invoke it or consume its output at a predictable point; internal concerns such as type mapping, bridge generation, and migration strategy remain outside the protocol.

### 3.1 Framing, Request Envelope, and Replies

- **Framing:** Write one UTF-8 JSON object to stdin and close stdin; read one UTF-8 JSON object from stdout. Stderr is diagnostic only. The manifest schema version fixes the request and reply format.
- **Request fields:** Requests carry `operation`, `session`, `slots` (the operation entry's `slots`, or `{}` if omitted, passed unchanged), and the selected `unit` when applicable (`prepare` requires `unit`).
  - `session` contains absolute paths `root` (project root) and `workspace` (target workspace), `target` (the session's target pinned at `ata start`), and optional `source` when the session was pinned with `--source` ([State and Trust](state-and-trust.md)). Both `target` and any pinned `source` are declared by the manifest, so operations may branch on them; target-specific analysis is legitimate.
- **Reply & failure rules:** Successful process exits return one validated `{"ok": ...}` or `{"error":{"code":"…","message":"…"}}` (for example, `build_failed`). Timeout, nonzero exit code, malformed JSON, or invalid reply payloads fail the operation immediately without fallback.

### 3.2 Composition Modes

| Mode | Behavior |
| --- | --- |
| `default` | Run the runtime-supplied `command`: a host command (Section 2.4) named explicitly by argument vector, never by a runtime-specific built-in selector. The default `discover` is `["ata", "operation", "discover"]` and the default `prepare` is `["ata", "operation", "prepare"]` (Section 3.3). |
| `own` | Run the manifest's declared `command` without a default. |
| `refine` | Run the default `base` first. Pass the manifest's `command` the original request augmented with `default_output` (the validated `ok` payload). The command returns the replacement payload. Refuse if either stage fails. |

Every operation entry may carry `slots`, an object passed unchanged in each request of the operation, in every stage. It configures the operation's command, as a component's `slots` configure the component (Section 5.1).

### 3.3 Operation Contracts

| Operation | Requirement | Success Payload (`ok`) and Semantics |
| --- | --- | --- |
| `discover` | Required | `{"units":[...]}` with distinct unit identifiers; an empty list is valid. Each entry is `{"id": "<unit>", "source": "<source>"}` naming a declared source in `sources`, or a bare string `<unit>` only when the manifest declares exactly one source. |
| `prepare` | Required, per target | `{"artifacts":{...}}` mapping binding names to paths relative to `session.workspace`. Must name every prepared output used for execution or evidence; the map may be empty when the target runs in place and nothing is prepared, and then target evidence binds no workspace file. Optional `target_artifact` designates a key from `artifacts` for the target executable or native artifact. The host resolves paths within the workspace and binds the files before use. An artifact may be a folder, which is bound like a folder of `shared_files` (Section 2.1), and the path `.` names the whole workspace; `target_artifact` must designate a file, and a checker's `inputs.artifacts` can receive file artifacts only. |

**Default operations:** the host commands that a `default` or `refine` entry names. Each replies like any operation command, refusing with an `error` reply.

- **Default `discover`** (`ata operation discover`) returns the entries of the manifest's `scenario_pools` as `{"id", "source"}` objects, or as bare unit IDs when every entry is a bare binding name (one declared source), reading the session's manifest in its working directory (the manifest directory), under the file name that the host gives it in the environment variable `ATA_MANIFEST_FILE`. It returns the same units for every target.
- **Default `prepare`** (`ata operation prepare`) reads its configuration from the request's `slots`, the `slots` of the session target's `prepare` entry, whose members are all optional and no others are allowed except `x-` extensions:
  - `build`: an argument vector run once per request with `session.workspace` as its working directory and no stdin. Its executable must be a bare name resolved as in Section 2.4; its arguments pass verbatim and may name workspace-relative paths. Its stdout and stderr are diagnostic. A failed start or nonzero exit refuses the operation with `build_failed`.
  - `env`: an object of string variables applied to the `build` command's environment (on top of the scrubbed host environment); variable names must be nonempty and contain no `=` or NUL, and values must contain no NUL.
  - `artifacts`: the `artifacts` map to return, `{}` if omitted. An interpreted target that declares no `build` lists its source files, or the folder that holds them, here so that target evidence binds them.
  - `target_artifact`: returned as the reply's `target_artifact`.

**Operation invariants:**
- Before starting requested work, refuse missing or incompatible requirements explicitly and name what is unsupported; there is no generic fallback that makes an unsupported migration appear supported.
- Discovery does not require drivers.
- Cutover (rebinding callers to the target) is a project-owned step after the gate, outside ATA; there is no operation for it.
- Execute scenarios only through the host's built-in runner and the configured drivers, and do not skip configured inputs or checks the work calls for.
- Before use, validate prepared outputs and reject ambiguous artifact resolution; bind what actually runs.

---

## 4. Runner and Driver Protocol (ADR-002, ADR-018)

### 4.1 The Runner

The runner is the host's built-in execution loop that launches drivers. It is part of the host, not a manifest component, and a manifest cannot replace it. The host runs it once per side and scenario selection. The kernel supplies the frozen ordered `{scenario_id, body}` list and receives the reply; the kernel does not supply execution configuration.

- **Execution:** The runner launches the side's driver (Section 4.2), checks its negotiation (Section 4.4), and sends each assigned scenario to the driver at most once by construction: one or more `execute` calls partitioning the selection under `batch` (the reference host sends one scenario per `execute` call to the same long-lived driver process), or one `begin` and one `step` per step under `sequence`. It never retries a scenario. What a driver does inside a call is outside this guarantee (Section 5.3).
- **Per-scenario timeout:** When a scenario's `execute` (or `begin`/`step` under `sequence`) call exceeds the host call deadline (30 s default in the reference host), the runner terminates the driver process, records that scenario as a `failures` entry `{"scenario_id": "<id>", "reason": "timeout"}` (discarding any buffered observations for that scenario), and if more scenarios remain and the consecutive-timeout guard has not been reached, restarts the driver (`initialize`) and continues with the remaining scenarios.
- **Consecutive-timeout guard:** After a bounded number of consecutive timed-out scenarios (3 in the reference host), the runner stops without restarting or sending further scenarios and returns the collected `{observations, failures}` reply so observations from earlier scenarios are preserved while unsent scenarios become `missing` (failing completeness fast). Any non-timeout scenario resets the consecutive counter.
- **Runner reply:** `{observations, failures}` collected from the driver.
  - Observations use the canonical format in ADR-016.
  - Each failure entry is `{scenario_id, reason}` with no observations for that scenario.
  - Reject replies containing unassigned or repeated failure IDs, or any failure accompanied by observations for the same scenario.
  - A failed runner invocation (the driver cannot start, negotiation fails, `initialize` or `shutdown` times out, a driver restart fails, or a non-timeout call fails) leaves all its assigned observation points `not-run` ([Verification](verification.md)).
  - A valid reply covers every assigned scenario, but is not itself a completeness claim: every planned point of an assigned scenario without a usable record in that reply is `missing` (carrying the failure reason when the reply reports that scenario as failed).
- **Confidentiality:** Driver requests carry only scenario ids and bodies; they must exclude baselines, expectations, hidden arm labels, pool provenance, and comparison policy.

### 4.2 Driver JSON-RPC 2.0 Transport

The runner launches a driver process for one side of one session. Drivers speak JSON-RPC 2.0 over UTF-8 NDJSON on stdin/stdout:
- Writers terminate each message with `\n` (LF); readers split on LF only (a preceding `\r` is JSON whitespace). Stderr is diagnostic only.
- Only one request may be in flight at a time. Each reply must match the request `id` and contain exactly one of `result` or `error`.
- A malformed reply, premature EOF, or timeout fails the call and terminates the driver connection; a valid JSON-RPC `error` fails the call. A timeout during `initialize` or `shutdown` fails the invocation, whereas a timeout during `execute`, `begin`, or `step` is handled as a scenario-local `timeout` failure per Section 4.1. Non-timeout transport faults (malformed reply, premature EOF, JSON-RPC `error`, or a failed driver restart) terminate the session and fail the whole invocation.
- The first call on every driver connection must be `initialize`.

### 4.3 Driver JSON-RPC Methods

| Method | Parameters | Result |
| --- | --- | --- |
| `initialize` | Offered `protocols`, `side`, absolute `root` for driver-local relative paths, `slots` passed unchanged (or `{}`), and `bindings` (`files`, `lock_files`, `artifacts` maps from local keys to resolved absolute paths, restricted to this driver, and the members for project files and folders of Section 2.2 when the driver declares such inputs). | Selected `protocol`, driver `name`, `version`, `execution`, supported `observations`. |
| `execute` | Under `ata-driver-batch/0` (`batch`): `scenarios`, a partition of the assigned array of `{scenario_id, body}` (one scenario per call in the reference host). | `observations` and `failures` in the runner reply shapes above. |
| `begin` | Under `ata-driver-sequence/0` (`sequence`): `scenario_id` and `step_count` (positive length of the scenario's `steps` array). Starts fresh driver-managed scenario state; at most one scenario may be active. | `null`. |
| `step` | Under `ata-driver-sequence/0` (`sequence`): `scenario_id`, `index` (zero-based consecutive step index), `step` (the ADR-016 step), and `points` (point names mapped to their declared `components` arrays, empty if none are anchored at this step). | `{"observations":[...]}` for exactly those points, captured after executing this step, or `{"failure":{"reason":"…"}}` if the scenario cannot continue. |
| `shutdown` | `{}` | `null`, followed by a successful process exit. |

### 4.4 Driver Negotiation and Execution Semantics

- The runner offers a protocol matching the declared `execution` shape and validates the `initialize` response against the manifest: negotiated `protocol`, driver `name` and `version`, `execution` shape, and declared `observations` capabilities.
- A capability negotiated in `initialize` never enables observation names omitted from the manifest.
- Under `ata-driver-sequence/0`:
  - The driver retains state across steps of an active scenario, captures observations for anchored points before accepting the next step, and discards scenario state upon completing the last step or upon a scenario failure.
  - Observations are buffered until the scenario completes; on a scenario failure, discard its buffered captures and return a `failures` entry with `scenario_id` and `reason`.
  - Steps sent out of order or outside an active scenario are JSON-RPC protocol errors, not requests to retry or reset.
  - A `step` `observations` result that omits a point anchored at that step or adds any unanchored point is a protocol error; a `failure` result stays scenario-local.
- Only the runner and driver interpret `steps` or negotiated shape names; the kernel remains agnostic to execution shape. Drivers implementing single-call functions follow the normative function-call observation profile in [Data Model](data-model.md#26-function-call-observation-profile); drivers that run a program per step follow the normative [command observation profile](data-model.md#27-command-observation-profile). How the HTTP driver observes files is in [HTTP service files](data-model.md#28-http-service-files). The reference host ships a command driver as the host command `["ata", "driver", "command"]` (Section 2.4), which negotiates `ata-driver-batch/0` or `ata-driver-sequence/0` as the manifest's `execution` declares.
- A target program exception during scenario execution is reported inside `result.error` (ADR-016), whereas unrunnable scenarios (malformed inputs, missing exports, unrepresentable values) become `failures` entries and a call-wide driver or infrastructure failure must be returned as a JSON-RPC `error` failing the entire runner invocation.

---

## 5. Configuration, Session Scope, and Evidence Binding (ADR-018, ADR-025)

### 5.1 Shared Slot Configuration

`slots` is the wire field for implementation-local configuration, not a universal hook mechanism. Only two driver settings carry shared standard semantics:

- `value_codec`: selects a binding key in the driver's `files` (resolved through `bindings.files`) for native ↔ ADR-015 value conversion and optional driver error-kind specialization. The driver documents its codec ABI and the default behavior when `value_codec` is omitted, and separates archive-import compatibility profiles from the standard function-call observation profile. If the selected codec (configured or default) fails to load or cannot represent a required value, the driver must fail rather than falling back to another codec.
- `observations`: declares supported observation component names (standard names such as `result`, `stdout` or `exit_code`, or `x-` extensions; ADR-016). Omitting `observations` declares no supported observations.

A driver that implements a normative observation profile also reads the slots that profile defines, such as `program`, `run_files`, `env`, `output_files`, `timeout_seconds` and `memory_mb` of the [command observation profile](data-model.md#27-command-observation-profile). The HTTP driver reads `run_files`, `output_files` and `memory_mb` too ([HTTP service files](data-model.md#28-http-service-files)). Any other slot is the driver's own configuration.

### 5.2 Session Scope

A session binds one manifest (either a shared `manifest_name` or a project-relative `manifest` path, mutually exclusive), one of its declared targets, an optional `source` pin (`--source`), and whether manifest snapshotting is active (`snapshot`, default `true`; `false` under `--no-snapshot`) ([State and Trust](state-and-trust.md)). Composition is resolved per session from that manifest (from the active kernel-owned snapshot when `snapshot` is `true`): the top level plus the selected target's section; other targets' sections and bindings take no part in the session. Each unit uses the `sources.<S>.driver` and `targets.<R>.sources.<S>.compare` of its own declared `source`. Each instance receives only its own configuration and bindings. A driver reused across concurrent sessions must not share a process or mutable codec state between them. Session scope separates behavior, not privilege: it does not provide security isolation.

### 5.3 Canonical Digests and Evidence Binding

- All digests use `sha256:` followed by 64 lowercase hexadecimal digits.
- Hash JSON artifacts over the canonical text defined in ADR-015 item 9, and hash non-JSON files over their raw bytes.
- A component's `{name, version, digest}` identity uses the declared driver `name` or the named component's map key. Compute its `digest` over the canonical JSON map from the component's listed `files` binding keys to their file digests (even when there is only one file), including both implementations and active extensions.
- A checker's `digest` also covers its configuration: compute it over the canonical JSON object `{"entry": <its checkers entry as declared>, "files": <that map>}`. A gate policy pins this digest ([Verification](verification.md)), so a checker whose command, slots, declared inputs, extensions or files changed cannot satisfy a check approved for the old one. The bytes of its declared `inputs` are not part of the identity: they are what the checker examines, and target evidence binds them (`file.<key>`, `lock.<key>`, `prepared.<key>`), so an approved checker stays approved while the target it checks changes. `ata` lists each checker that the session target declares with its name, version and this digest, in text and with `--json`, because a gate policy needs them.
- **Binding references:** A command reference (Section 2.4) enters the declared entry by key, never by path, and the bytes it names are bound by that binding: `file.<key>` (and the component's file map), or `prepared.<key>` for an artifact, which target evidence binds like every prepared artifact. Moving a referenced file to another path with identical bytes therefore leaves baselines and checker identities unchanged (target evidence still changes, because it binds the manifest), while moving a file that a command spells as a path changes the entry and with it everything the entry binds. The host hashes a referenced artifact as part of the target revision before launching it, and a change during collection invalidates the run like any other binding change.
- **Host identity:** For a host command (Section 2.4), the host identity is the canonical JSON object `{"version": <the host's version>, "digest": <byte digest of the launched host executable>}`. It stands in for the files the host implements:
  - A component whose command is a host command adds it to its digest input: a checker hashes `{"entry", "files", "host"}`, and any other component hashes `{"files": <its map>, "host": <host identity>}` instead of the bare map.
  - Target evidence binds the canonical digest of the host identity under the binding name `host` when any command in the session's manifest view (below) is a host command.
  - A baseline binds the host identity when the original driver's command is a host command.
  - A host upgrade therefore invalidates the baselines, target evidence and checker approvals that depend on the host, and leaves the others valid.
- Bind evidence by side:
  - **Target evidence** binds the session's manifest view and **every** `files`, `lock_files` and `shared_files` entry visible in it, not only those belonging to currently selected components, plus the prepared artifacts it used. The manifest view is the canonical manifest with `targets` reduced to the session target's entry; its digest is the `manifest` binding. The sections and bindings of other targets are not bound, so editing another target leaves this target's evidence valid. The gate report records the target's `required_commands` results (Section 2.1) as a separate `required_commands` member, mapping each prerequisite name to `{"stdout": <recorded stdout>}`; the declared entries are already bound through the manifest view.
  - **A baseline** binds only original-side inputs for that unit's source: the unit's `source` name, that source's driver entry (`sources.<S>.driver`) as declared, its `required_commands` as declared (when nonempty), its `files` and `inputs` (`files`, `lock_files`), every `original_files` and `shared_files` entry, `ignored_names` when it is declared and not empty, original-side extension bindings, and the recorded scenarios. All of these except the recorded scenarios and the unit's `source` name enter the original `revision`. The scenario pool does not: the baseline set lists its scenarios itself, so adding an input leaves the `revision` and the earlier records valid, and the kernel compares the pool with the baseline by `scenario_id` ([State and Trust](state-and-trust.md) §5.1). A pool that the source driver also declares in its `files` or `inputs` still enters the `revision` through that declaration. A baseline never binds the manifest digest, another source's section, or any target section or its bindings, so editing target-side configuration, adding another target, or editing an unrelated source leaves a recorded baseline valid ([State and Trust](state-and-trust.md)); changing a unit's `source` makes its baseline stale. The original driver's `inputs` cannot name prepared `artifacts`, which belong to the target side.
  - **Prerequisite results:** a reproduced baseline set records the source's `required_commands` results as a separate `required_commands` member in the same shape as the gate report's, so the baseline digest covers the stdout the recording ran under. An `observed` baseline runs no source checks and omits the member. A reproduction whose source check prints other stdout than the baseline set records fails baseline reproduction and names the prerequisite, so a baseline recorded under one interpreter does not silently gate on another; an entry declaring `version` or `pattern` instead accepts any stdout its passing check prints, since the tool stated which toolchains it accepts and the observations are still compared exactly. An addition ([State and Trust](state-and-trust.md) §5.3) accepts the check results of its own runs by the same rule and keeps the recorded member unchanged. Making sealed inputs ([Verification](verification.md) §4.2) compares the check results of its runs with the baseline set by the same rule. When they do not agree, no batch is stored, and the reason names the prerequisite.
- **Folders:** The digest of a bound folder is that of the canonical JSON object `{"format": "folder/0", "entries": {...}}`. `entries` maps the path of each entry from the folder, with `/` between its segments, to `{"digest": <byte digest>}` for a file, `{"link": <text of the link>}` for a symbolic link, and `{"folder": true}` for a folder that holds no entry. Other folders have no entry of their own. What Section 2.1 leaves out has none either, and does not count when deciding whether a folder is empty. Permissions and times are not bound. A bound path that is itself a link to a file or folder binds what it leads to.
- Binding names project as follows:
  - File bindings: `file.<key>`
  - Lock file bindings: `lock.<key>`
  - Prepared artifact bindings: `prepared.<key>`
  - Shared file bindings: `shared.<key>`
  - Reserved binding names: `manifest`, `contract`, `policy`, `baseline-set`, `target-artifact`, `scenario-pool`, `host`.
- If execution uses a prepared target executable or native artifact, `prepare` must designate it via `target_artifact` so the host also binds its byte digest under `target-artifact`. Refuse any missing, unresolved, or inconsistent designation.
- A named migration contract file's byte digest never replaces the approved contract's canonical digest.
- Refuse binding name collisions and unresolved references before process launch or, for prepared artifacts, before use.
- Any binding that changes during collection invalidates that run; any binding that changes later invalidates the evidence that depended on it.
- Bindings identify required inputs; they do not by themselves prove that an unconfined runner or driver actually executed them, loaded them, or avoided hidden retries. The built-in runner sends each scenario once (Section 4.1); a retry inside a driver is a documented gap ([State and Trust](state-and-trust.md#8-trust-boundaries-and-security-assumptions-adr-019)).

---

## 6. Agent Tools over MCP (ADR-002)

The reference server (`ata-mcp`) gives an agent the daily commands of the CLI as seven tools. Each tool does what its command does, through the same runtime function, and answers with the same object as the command's `--json`, always as on the agent channel ([State and Trust](state-and-trust.md) §8).

| Tool | Command | What it does |
| --- | --- | --- |
| `ata_status` | `ata` | Says where the work stands ([Verification](verification.md) §4.4). Agents call it first. |
| `ata_start` | `ata start` | Sets up the migration (via unified `manifest` path-or-name or `--old` / `--new`) and records the original, `--again` included. |
| `ata_diff` | `ata diff` | Compares the new program with the old one during work ([Verification](verification.md) §4.6). |
| `ata_add` | `ata add` | Adds inputs ([State and Trust](state-and-trust.md) §5.3), or saves or removes a generator. Capture (`ata add --record`) is CLI-only and not exposed in `ata-mcp`. |
| `ata_final` | `ata --final` | Runs the final check ([Verification](verification.md) §4.4). |
| `ata_inputs` | `ata inputs` | Lists the visible recorded inputs ([Verification](verification.md) §6.5). |
| `ata_propose` | `ata propose`, `ata remove-inputs` | Proposes a migration contract or the removal of inputs, always with a reason. It never proposes a gate policy. |

- **Project:** each tool takes an optional `project` when the server is not started for one project.
- **No decision authority:** no tool approves or rejects, sets the decision mode, recovers history, replaces a manifest snapshot that the user chose, or shows hidden or unused sealed inputs. What needs the user in the CLI needs the user here too. A proposal takes effect at once only under a decision mode that covers it, and the reply says so ([State and Trust](state-and-trust.md) §6.4).
- **Running the final check again:** `ata_final` follows the rules of `--again` on the agent channel ([Verification](verification.md) §4.4), so under `ask` it cannot force a run.
- **Rules for the agent:** `ata-mcp` sends the rules for writing the target, and only those, in the `instructions` of the `initialize` result.
