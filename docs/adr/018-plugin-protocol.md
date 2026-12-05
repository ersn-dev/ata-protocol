# ADR-018: Local plugin protocol

- Status: Proposed; to be revised per ADR-025
- Date: 2026-12-04

## Context

Source plugins discover and record units; target plugins scaffold, build, replay and check
ports. The kernel must drive both without knowing their languages or toolchains.

## Decision

The kernel discovers `ata-plugin.json` only in the user's plugin directory, never by searching
the repository. The default is `$XDG_CONFIG_HOME/ata/plugins/<name>/` (`$HOME/.config` when
`XDG_CONFIG_HOME` is unset or not absolute). `ATA_PLUGIN_PATH`, when set, replaces this search
with a platform path list of directories, checked in order. Each entry may be a plugin root
containing `<name>/ata-plugin.json` or the directory of the named manifest itself.

A manifest declares the schema `urn:ata-protocol:schema:plugin:0`, plugin `name` and `version`,
`command` (an argument vector), and `roles`. Each role has a unique `id`, `role` (`source` or
`target`) and `lang`. Plugin names and role ids are nonempty single path components: neither
`.` nor `..`, and no slash, backslash, colon or NUL. The kernel validates both selectors before
looking up a plugin. It starts `command` without a shell; an executable containing `/` is resolved
against the manifest directory, otherwise it is resolved on `PATH`. Other arguments are passed
as written.

Target roles declare their required `checks` by unique id and their supported `observes` by
unique name. A name is `args_after`, `stdout`, or `x-<name>`, where `<name>` matches
`[a-z0-9][a-z0-9._/-]*`. An extension observation is a capability, not ignorable metadata.
The kernel refuses to record a trace requiring observations the selected target does not
declare. For verification, a role's identity comprises the negotiated plugin name and version,
role id, language, and declared checks and observations, if applicable. Checks and observations
are sets; declaration order does not change the identity.

Transport is JSON-RPC 2.0 over UTF-8 NDJSON (one LF-terminated message per line) on stdin and
stdout. Stderr is a log. The kernel is the only client, with one request in flight; one process
serves the session. The reply id must match the request id. A malformed reply, EOF or timeout
(default 300 seconds per call) fails the call closed and ends the session. A valid RPC error
fails the call, not the session. Readers reject duplicate members and accept the ADR-015
nesting floor inside envelopes.

The first call is `initialize`. The plugin selects a protocol from the offered list; the
selected protocol must be understood by the kernel, and the name, version and roles must agree
with the manifest. All role calls carry the id of the selected role. `root` (repository) and
`out` (target workspace) are absolute paths. `unit` is a unit id except in `target.scaffold`
and `target.run`, where it is an IDL unit.

| Method | Parameters | Result |
| --- | --- | --- |
| `initialize` | `protocols` (includes `ata-plugin/0`) | `protocol`, `name`, `version`, `roles` |
| `source.discover` | `role`, `root` | `idl` (ADR-017) |
| `source.revision` | `role`, `root`, `unit` | `revision` |
| `source.record` | `role`, `root`, `units` (ids) | `traces` (one ADR-016 JSONL string per requested unit, in request order) |
| `target.scaffold` | `role`, `root`, `out`, `unit` | `files` (paths relative to `out`) |
| `target.revision` | `role`, `root`, `out`, `unit` | `revision` (cheap, covers code, runner and build configuration for the unit) |
| `target.prepare` | `role`, `root`, `out`, `unit` | `revision` (the revision built) |
| `target.run` | `role`, `root`, `out`, `unit`, `revision`, `observes`, `cases` | `revision`, `observed` |
| `target.check` | `role`, `root`, `out`, `unit`, `revision` | `checks` (each `id`, `passed`, optional `detail`) |
| `shutdown` | empty object | `null`, then exit |

`target.scaffold` is idempotent: it creates only missing files and never overwrites or deletes
existing files. It succeeds when the unit's files already exist and returns the unit's file
paths, whether each file was newly created or already present.
If a target cannot represent an IDL type (including an explicit `unknown`), it must return a
role failure identifying the unsupported type rather than guess its representation.

`target.run` receives cases with `case_id` and `args` only; expected results are never sent.
Each observation carries `case_id` and the ADR-016 observation fields. The reply revision is the
requested revision; if it differs from the current revision, the call fails as a role error.
A program raising is an observation with an `error` result; a failed build or runner is a
role error. Error codes: `-32601` unknown method, `-32602` bad parameters, `1` role failure.
Each error has a message saying why.

[`plugin.schema.json`](../../schemas/plugin.schema.json) and
[`plugin-rpc.schema.json`](../../schemas/plugin-rpc.schema.json) define message shapes.
The kernel also checks rules that require session context, including the reply id, negotiated
metadata and the method whose result a reply carries.

## Why

Stdio keeps deployment local and language-neutral. Negotiation separates installed metadata
from what actually started, and revision-bound replay prevents using a different build from the
one prepared. Sending inputs only gives the runner no expected results to echo.

## Rejected alternatives

- Repository-local discovery: checking out a repository must not select a program to execute.
- A shell command string: quoting would vary by platform and conceal the actual argument vector.
- A separate process per call: loses session negotiation and cannot keep a prepared runner alive.

## Consequences

Plugins are trusted code explicitly installed by the user. They run without confinement;
sandboxing is deferred. A protocol can grow without changing the role interfaces for existing
plugins because the transport version is negotiated.
