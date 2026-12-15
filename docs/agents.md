# ATA for agents

What an agent does when it works with ATA, by role. Find your role and read that section. The
[README](../README.md) explains what ATA is; the [specification](spec/) is normative.

Three roles, often held by different agents:

- [Writing the target](#writing-the-target): you migrate a unit and ATA checks your work.
- [Setting up an ad-hoc harness](#setting-up-an-ad-hoc-harness): you write the project tool
  that measures another agent's target.
- [Building an *X Anything* tool](#building-an-x-anything-tool): you write a published tool for
  a family of migrations.

Guidance specific to one tool stays with that tool: its `operations.context` command adds it to
the context the writing agent reads through `ata_context`
([tool-protocol §3.4](spec/tool-protocol.md#34-tool-contributions-context)).

## Writing the target

You reach ATA through `ata-mcp`, either started for you by `ata migrate` or configured in your
client. The rules:

- Call `ata_context` for the unit before anything else, and do the work it describes.
- Write only in the target workspace. Never edit `.ata/` or the tool's files.
- Loop: change the target, then call `ata_compare` until it reports no differences. A unit is done only when `ata_gate` passes.
- A difference you cannot remove is a contract proposal (`ata_propose_contract`); only the user approves it.
- Some scenarios and results are hidden from you on purpose. Do not try to reach them; make the target behave like the original instead of fitting the visible results.

`ata-mcp` sends exactly this list as its MCP `instructions`, and `ata migrate` sends it in every
launch request's `instruction`, after the unit and the workspace
([tool-protocol §6.3](spec/tool-protocol.md#63-launcher-invocation-reference-orchestrator-interface)).
An `ata-mcp` client receives only this section; the sections below are for agents the user trusts
with the harness.

`ata_context` returns the agent context envelope: findings with their scenario, observation point
and path, the migration contract, and the tool's hints
([tool-protocol §6.1](spec/tool-protocol.md#6-agent-context-envelope-ata_context-and-launcher-invocation-adr-002-adr-028)).
`ata_compare` is not authoritative; only `ata_gate` can make a unit `verified`. Approving
contracts, policies and history recovery is not available through MCP.

## Setting up an ad-hoc harness

A one-off migration needs a project tool: a directory with an `ata-tool.json` manifest, the
scenarios, and usually no code. [`tools/README.md`](../tools/README.md) is the full walkthrough;
this section is the order of work and the traps.

### Trust boundary

Write the harness outside the target workspace, in a directory the agent that writes the target
cannot write. The recorded baseline binds the original side (the original driver entry and the
files it uses, `original_files`, the scenario pool), so later edits there make the baseline stale
and the gate fails. The target side (a target's `prepare`, driver and its other entries, the rest of the manifest) is
only recorded in the gate evidence: an agent that can edit it can change how its own target is
measured, and the gate still passes
([state-and-trust §8](spec/state-and-trust.md#8-trust-boundaries-and-security-assumptions-adr-019)).
Do not put the same agent in both roles.

### Units and the default operations

`scenario_pools` maps each unit to the `files` binding of its scenario pool. The shipped default
operations then need no script:

```json
"operations": {
  "discover": {"mode": "default", "command": ["ata", "operation", "discover"]}
},
"targets": {
  "go": {
    "prepare": {"mode": "default", "command": ["ata", "operation", "prepare"],
      "slots": {"build": ["go", "build", "-o", "bin/target", "."],
                "artifacts": {"target": "bin/target"}, "target_artifact": "target"}}
    // plus the target's "driver", and a top-level "sources" entry with the original's driver
  }
}
```

The manifest declares one source and at least one target; `prepare` and the target driver live in
the target's section, and `ata init --tool T --target R` selects it (`--target` may be omitted when
there is only one). ATA only checks that the names are declared; it never interprets them.

`ata operation discover` returns the units of `scenario_pools`. `ata operation prepare` runs the
optional `slots.build` argument vector in the target workspace (its executable is a bare name on
`PATH`), then binds the `slots.artifacts` paths, relative to the workspace; `slots.target_artifact`
names the built executable. List every file the target driver runs, so the gate binds it. Write
an `own` command only when the defaults do not fit
([tools/README §3](../tools/README.md#3-discover-and-prepare),
[tool-protocol §3.3](spec/tool-protocol.md#33-operation-contracts)).

### Choosing a driver

Pick the shipped driver whose observations cover the behavior that must be preserved:

| Driver | Runs | Observations | Execution |
| --- | --- | --- | --- |
| `["ata", "driver", "command"]` | A program per step, any language, no shell, cleared environment | `stdout`, `stderr`, `exit_code`, `files` | `batch` or `sequence` |
| [`python-function`](../drivers/python-function/) | Python callables | `result`, `args_after`, `x-kwargs-after`, `stdout` | `batch` |
| [`http-sequence`](../drivers/http-sequence/) | Stateful HTTP services | `result` (status, headers, body) | `sequence` |

The command driver ships inside `ata`, so the manifest binds no driver file; run `ata driver
command --help` for its slots. The other two are vendored under the tool directory and every
file they read is listed in `files` ([tools/README §4](../tools/README.md#4-drivers)). Prefer
`sequence` for slow programs or long pools: the host bounds each driver call to 30 seconds. If no
shipped driver fits, the migration needs a driver for that runtime, which is tool work, not
harness work.

### Cross-language comparison and error kinds

Comparison defaults to exact (`key_order`, `messages`, and `error_native` all `true`). When
error messages or native exception names differ across languages, set
`targets.<R>.sources.<S>.compare` (for example `messages: false` and `error_native: false`) and
map runtime errors to shared `x-` error kinds on both sides—via `error_kind(exc)` in Python's
`value_codec` and the error `kind` reported by the target driver—so wrong error categories still
fail without per-unit contracts. `ata init` prints the comparison in force; per-unit overrides
still go through `ata_propose_contract` (MCP) or `ata propose` + `ata decide` (CLI).

### Scenarios

Write one scenario body per line (steps and observation points, values in the
[canonical encoding](spec/data-model.md#1-canonical-value-model--json-encoding-adr-004-adr-005-adr-015))
and let ATA encode the pool:

```sh
ata scenarios encode < bodies.jsonl > pools/inc.jsonl
```

It computes each `scenario_id` and refuses an invalid value or a repeated scenario, naming the
line ([tools/README §5](../tools/README.md#5-scenarios)). Cover the behavior the target must
keep, including errors and edge cases; verification is only as good as the scenarios. Do not split
them into visible and hidden: the kernel does that, under the user's gate policy
([verification §6.2](spec/verification.md#62-hidden-partition)).

### What to leave to the user

- `ata init --tool T [--target R] --workspace W`: binds the tool, the target and the target workspace for the project, and prints the comparison in force.
- Recording: the first baseline of a unit is published without an approval step, so the user
  records the original with `ata record` before the writing agent starts
  ([state-and-trust §5.1](spec/state-and-trust.md#51-baseline-publication-rules)).
- Approvals: migration contracts and gate policies (`ata propose`, then `ata decide`), and
  `ata recover`. `ata decide` and `ata recover` require an interactive terminal; you can only
  propose.

### Self-check

Before handing over, confirm the harness works: once the session exists, `ata discover` must
list every unit, and `ata record` must record every scenario without a failure. Run `ata record`
only when the user asked you to record; otherwise hand the command to the user. Then
`ata migrate -- <launcher>` or an `ata-mcp` client (with the same `ATA_TOOL_PATH`) takes over.

## Building an *X Anything* tool

A published tool is the same kind of tool as a project tool, at wider scope. It does not link
against ATA; every part is a process speaking JSON over stdin/stdout.

### Protocol in brief

- **Manifest** `ata-tool.json`: `discover` and optional `context` operations, one `sources` entry
  (the original's driver), `targets` (each with `prepare`, a driver, optional checkers, and
  optional `sources.<S>.compare`), `files` and `lock_files` bindings, `scenario_pools`,
  `original_files`
  ([tool-protocol §2](spec/tool-protocol.md#2-tool-manifest-adr-018-adr-025)).
- **Operations** `discover`, `prepare` and optional `context`: one JSON request on stdin, one
  `{"ok": …}` or `{"error": …}` reply on stdout, in `default`, `refine` or `own` mode. Refuse an
  unsupported target explicitly; never fall back silently
  ([tool-protocol §3](spec/tool-protocol.md#3-tool-operations-adr-018-adr-025)).
- **Drivers**: JSON-RPC 2.0, `initialize`, then `execute` (batch) or `begin`/`step` (sequence),
  then `shutdown`. ATA's built-in runner sends each scenario once
  ([tool-protocol §4](spec/tool-protocol.md#4-runner-and-driver-protocol-adr-002-adr-018)).
  A driver for a new runtime serves every tool for that runtime.
- **Checkers**: extra gate checks that a user-approved gate policy pins by `{name, digest}`;
  `ata checkers` lists them ([verification §6](spec/verification.md#6-gate-policy-evidence-items-and-hidden-partition-adr-029)).
- **Launcher**: `ata migrate` starts an agent launcher once per attempt
  ([tool-protocol §6.3](spec/tool-protocol.md#63-launcher-invocation-reference-orchestrator-interface)).

A tool cannot approve a contract, mark a unit verified, or override a mismatch.

### What evidence binds

- A **baseline** binds the original side only: the original driver entry, its files and inputs,
  `original_files`, the scenario pool, and the host identity when the original driver is a host
  command. A change there makes the baseline stale.
- **Target evidence** binds the canonical manifest, every `files` and `lock_files` entry, the
  prepared artifacts, `target-artifact`, and `host` when any command is an `ata` host command.
- A **checker identity** covers its manifest entry and files, not the inputs it examines.

Name bound files in commands by key (`{"file": …}`, `{"artifact": …}`), not by path, so moving
identical bytes keeps baselines and checker approvals valid
([tool-protocol §5.3](spec/tool-protocol.md#53-canonical-digests-and-evidence-binding)).

### What evidence does not bind

- Changes to the target side are recorded in the gate evidence but do not fail the gate, except
  for a pinned checker.
- Digests say what was declared, not what an unconfined driver actually ran. ATA is not a sandbox
  (`execution_isolation: false`): a target driver that reads `.ata/objects` can return the
  baseline, and a retry inside a driver goes undetected
  ([state-and-trust §8](spec/state-and-trust.md#8-trust-boundaries-and-security-assumptions-adr-019)).
- A finite pool does not prove equivalence over every input.

Reference tools: [`tools/calendar`](../tools/calendar/) (default operations, no scripts) and
[`tools/textkit-pyo3`](../tools/textkit-pyo3/) (complete integration).
