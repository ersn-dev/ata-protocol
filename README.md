<h1 align="center">ATA — Anything To Anything</h1>

<p align="center">
  <b>Shared infrastructure for verified software migrations: record what the original does, check what the port does, and let only evidence decide.</b>
</p>

<p align="center">
  <a href="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/ersn-dev/ata-protocol/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
  <img alt="Status: experimental" src="https://img.shields.io/badge/status-experimental-orange.svg">
</p>

<p align="center">
  <a href="docs/STATUS.md">Status</a> · <a href="docs/spec/">Specification</a> · <a href="docs/decisions.md">Decisions</a> · <a href="CONTRIBUTING.md">Contributing</a>
</p>

ATA is a general-purpose software migration toolkit built for developers, coding agents, and independent migration tools.

- **For coding agents:** a migration loop with recorded baselines, precise mismatch evidence, and a gate the agent cannot talk its way past.
- **For tool authors:** build your own *Go Anything* or *Java Anything* on top of ATA instead of rebuilding recording, replay, comparison, and state.
- **For everyone:** language-neutral formats and protocols. ATA is written in Rust; the tools built on it do not have to be.

> [!NOTE]
> ATA is under active development. The reference runtime works end to end, but its interfaces are drafts and change without notice. This README separates what works **today** from where the project is **going**.

## Why Anything To Anything?

The idea for ATA came from [rust-anything](https://github.com/erkamyaman/rust-anything), a tool that helps coding agents migrate software to Rust and verify that the resulting implementation preserves its behavior.

While looking at its approach, a question came up: how much of the infrastructure behind a Rust migration is actually specific to Rust?

Recording behavior, generating test cases, replaying inputs, comparing outputs, managing state, and coordinating agents are problems that appear in many kinds of migrations. A developer migrating Java to Go needs much of the same infrastructure as someone migrating Python to Rust, replacing a database, or changing a web framework.

Rather than building another migration tool with a different destination, ATA takes the common parts of these workflows and makes them reusable, so that a *Go Anything*, a *Java Anything*, or a one-off migration does not have to rebuild them.

Hence the name: **Anything To Anything.**

ATA is not intended to support every transformation by itself. It is a foundation on which transformations can be supported independently.

## How it works

A migration involves two implementations: an original and a port.

ATA runs scenarios against the original, records the relevant observations, and uses them to evaluate the port. Observations can include return values, errors, mutations, output, or other effects exposed by an execution driver.

```mermaid
flowchart LR
    S([Scenarios]) --> O
    S --> P
    subgraph rec [Record once]
        O[Original] --> B[(Baseline)]
    end
    subgraph rep [Replay every attempt]
        P[Port] --> Obs[Observations]
    end
    B --> C{Compare under the<br/>migration contract}
    Obs --> C
    C --> G{{Verification gate}}
    G -->|pass| V([verified])
    G -->|fail| E[Mismatch evidence<br/>for the next attempt]
```

The transformation itself is performed by an agent, a developer, or a specialized tool. When a discrepancy is found, the agent uses the evidence to investigate and try again. ATA maintains the migration state and decides whether the requirements are met.

For example, Python's `round` rounds halves to even, while JavaScript's `Math.round` rounds them up. A TypeScript port that uses `Math.round` compiles and passes ordinary tests, but a recorded scenario exposes the difference:

| Input | Original (`round`) | Port (`Math.round`) | Result |
|---|---:|---:|---|
| 2.4 | 2 | 2 | Match |
| 2.5 | 2 | 3 | Mismatch |
| 3.5 | 4 | 4 | Match |

In real applications, discrepancies involve database state, Unicode handling, serialization, error semantics, filesystem changes, or interactions between operations. The mechanism for finding them should not be reinvented for every language pair.

### What a run looks like

```mermaid
sequenceDiagram
    actor User
    participant ATA
    participant Agent
    User->>ATA: ata init, discover, record
    User->>ATA: ata port -- <agent launcher>
    loop each attempt
        ATA->>Agent: unit, workspace, MCP access
        Agent->>ATA: ata_context (findings, contract, tool hints)
        Agent->>Agent: write the port
        ATA->>ATA: replay scenarios, compare, gate
    end
    ATA-->>User: verified, or the exact mismatches
    Note over User,ATA: Only the user approves contracts and policies
```

A real gate on a deliberately wrong port, written by the repository's test launcher `ata-fake-agent` (output abridged):

```console
$ ata port --attempts 1 -- ata-fake-agent --wrong
"inc": 1 agent attempts
  Attempt 1: finished
  sha256:e399166d… after-call: preserve match
  sha256:69760727… after-call: preserve mismatch
    after-call:$.result.ok: type
      expected: 2
      actual: null
Gate failed for "inc": 1 match, 1 mismatch
  mismatches outside the approved contract
```

With a correct port, the same command ends in `Gate passed for "inc": 2 match` and `ata status` reports `"inc": verified`.

## Who ATA is for

ATA serves three kinds of users. For each, the table shows the goal, what works today, and the open work that closes the gap.

| You want to… | Goal | Today | Open work |
|---|---|---|---|
| **Migrate one project** | Point an agent at a project; it configures ATA's existing operations and drivers without writing integration code. | Works with a small harness that you or your agent write: see [Migrating one project today](#migrating-one-project-today). The agent loop, recording, comparison, and gate are ready. | [#38](https://github.com/ersn-dev/ata-protocol/issues/38) |
| **Build an *X Anything* tool** | Ship your own migration tool in its own repository with its own user experience; ATA provides recording, execution, comparison, state, the gate, and the agent loop. | Works: see [Building an *X Anything* tool today](#building-an-x-anything-tool-today). Interfaces are drafts, drivers are referenced by path, and one manifest describes one source/target pair. | [#33](https://github.com/ersn-dev/ata-protocol/issues/33), [#37](https://github.com/ersn-dev/ata-protocol/issues/37), [#47](https://github.com/ersn-dev/ata-protocol/issues/47) |
| **Write a reusable component** | Write a driver, scenario generator, or checker once and have unrelated tools reuse it. | Drivers, alternative runners, and checkers work. Other tools reference them by path. Scenario generators are not supported yet. | [#46](https://github.com/ersn-dev/ata-protocol/issues/46), [#47](https://github.com/ersn-dev/ata-protocol/issues/47) |

Whatever you build, some things are not yours to change: comparison, migration contract and policy approval, state, and the verification gate belong to ATA's kernel. A tool can contribute observations, evidence, and hints; it cannot mark a migration verified, approve a contract, or override a mismatch.

## Migrating one project today

You do not need a dedicated *Python-to-Node* product to migrate one Node.js service. Today, a one-off migration uses a small **harness**: an ATA tool that lives next to the project and is never published.

Why a harness at all, if an agent does the work? Because it is the measurement the agent must pass. ATA's kernel knows no languages, so the harness says how to find units, how to build the port, and how to run each side; and because you pin it at `ata init`, the agent porting the code cannot quietly rewrite its own checks.

1. **Write the harness** (or ask your agent to) in a directory outside the port's workspace: an `ata-tool.json` that reuses a shipped driver such as [`http-sequence`](drivers/http-sequence/) or [`python-function`](drivers/python-function/), a `discover` and a `prepare` script, and the scenarios to record.
2. **Pin it and record the original:**
   ```sh
   export ATA_TOOL_PATH=$PWD/harness
   ata init --original notes:original --target notes:port --out port
   ata discover && ata record
   ```
3. **Hand the port to an agent**, through `ata port -- <launcher>` or by giving the agent `ata-mcp` (started with the same `ATA_TOOL_PATH`). It reads the findings with `ata_context`, writes the port, and calls `ata_compare` and `ata_gate` until the gate passes.
4. **Review and decide.** Intentional differences become migration contract proposals that only you approve, with `ata decide`.

The goal is to drop step 1 for common cases: `ata init` with ready-made operations and a generic command driver, so that a harness is configuration rather than code ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)). If a harness proves useful beyond one project, it grows into an *X Anything* tool.

## Building an *X Anything* tool today

A tool is a directory with an `ata-tool.json` manifest and the commands it names. It does not import ATA or link against its Rust code: every operation is a command that reads one JSON request on stdin and writes one JSON reply on stdout. [`tools/textkit-pyo3`](tools/textkit-pyo3/) is a complete example that verifies rust-anything's PyO3 port of a Python module.

**1. Describe both sides in a manifest.** One manifest covers one migration pair: how to find units, how to build the port, and how to execute each side. The sketch below is abridged; a real manifest also binds its files and scenario inputs, as in `textkit-pyo3`.

```json
{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "go-anything",
  "version": "0.1.0",
  "operations": {
    "discover": {"mode": "own", "command": ["python3", "discover.py"]},
    "prepare":  {"mode": "own", "command": ["python3", "prepare.py"]}
  },
  "components": {
    "drivers": {
      "original": {"name": "python-function", "version": "0.1.0", "execution": "batch",
                   "command": ["python3", "drivers/python-function/driver.py"], "slots": {"module": "calc"}},
      "port":     {"name": "go-function", "version": "0.1.0", "execution": "batch",
                   "command": ["go-function-driver"], "slots": {"package": "calc"}}
    }
  }
}
```

**2. Write the two required operations.**

| Operation | Receives | Returns |
|---|---|---|
| `discover` | The session (`root`, `out`, side IDs) | `{"ok": {"units": ["calc", …]}}`: the units to migrate |
| `prepare` | The session and one `unit` | `{"ok": {"artifacts": {…}, "port_artifact": …}}`: the built port's files under the target workspace |

Everything specific to your tool stays inside these commands and your own code: type mapping, bridge generation, migration strategy.

**3. Execute each side with a driver.** A driver speaks a small JSON-RPC protocol and turns scenarios into observations. Reuse [`drivers/python-function`](drivers/python-function/) (Python callables) or [`drivers/http-sequence`](drivers/http-sequence/) (stateful HTTP services), or write one for your target language; once written, it serves every tool for that language.

**4. Optionally guide the agent.** An `operations.context` command adds your tool's hints to the context the agent receives through `ata_context`. `operations.plan`, a selected runner, and `components.checkers` (extra required checks such as a type checker) are also available.

**5. Install and run.** Put the tool directory under `~/.config/ata/tools/<name>/` (or a directory listed in `ATA_TOOL_PATH`), then, in the repository to migrate:

```sh
ata init --original go-anything:original --target go-anything:port --out port
ata discover
ata record                    # baseline from the original
ata port -- my-agent-launcher  # agent ports each unit; ATA verifies and gates it
ata status
```

`ata port` starts your agent launcher once per attempt with a JSON request on stdin ([launcher protocol](docs/spec/tool-protocol.md#63-launcher-invocation-reference-orchestrator-interface)); an agent can also drive the same steps itself through `ata-mcp`.

**Current limits for tool authors:** manifest keys and scenario inputs (`x-scenario-pools`) are drafts; drivers are referenced by file path, with no packaging yet; a manifest describes one source/target pair, and a recorded baseline cannot yet be reused for a second target ([#37](https://github.com/ersn-dev/ata-protocol/issues/37)). See the [tool protocol](docs/spec/tool-protocol.md) and [`tools/`](tools/) for details.

## Migration contracts

Preserving every behavior is not always desirable. If a migration is meant to fix a bug, exact comparison with the original rejects the correct implementation.

Suppose an API returns HTTP 500 for invalid input, and the migration should change it to 422 without affecting anything else:

| Scenario | Original | Expected | Port |
|---|---|---|---|
| Valid request | 200 | Preserve | 200 |
| Invalid input | 500 | 422 | 422 |
| Missing resource | 404 | Preserve | 200 |

The second row is an intentional improvement; the third is a regression. A migration contract records the difference:

| Category | Meaning |
|---|---|
| `preserve` | Match the original behavior. |
| `may-differ` | Permit a defined difference. |
| `must-change` | Satisfy a new expectation for existing behavior. |
| `out-of-scope` | Exclude behavior from the verification claim. |
| `new-requirement` | Satisfy a requirement without an original baseline. |

Contracts are approved by the user. Agents and tools may propose changes; they cannot authorize them. All five categories work today.

## Architecture

ATA sits between two ends that can each be anything. Drivers are the connectors: a driver for a language or runtime plugs that end in, and every migration from or to it can reuse it. ATA in the middle stays the same.

```mermaid
flowchart LR
    subgraph from [" Original: anything "]
        direction TB
        f1[Python library] ~~~ f2[Java service] ~~~ f3[Express API] ~~~ f4[(Oracle schema)]
    end
    d1[/driver\]
    core{{"<b>ATA</b><br/>record · replay<br/>compare · gate"}}
    d2[/driver\]
    subgraph to [" Port: anything "]
        direction TB
        t1[Rust crate] ~~~ t2[Go service] ~~~ t3[FastAPI app] ~~~ t4[(PostgreSQL schema)]
    end
    from <==> d1 <==> core <==> d2 <==> to
    ag([Agent · X Anything tool]) -.->|MCP · CLI| core
```

The ends shown are illustrations of the design; the drivers that exist today cover Python functions and HTTP services.

Inside, ATA separates reusable migration infrastructure from a closed verification kernel. Supporting a new language should never change the rules by which evidence is evaluated.

The kernel works with scenarios, observations, migration contracts, and evidence; it knows nothing about Python, Rust, HTTP, or any migration strategy. "Closed" refers to its authority, not to the visibility of its source.

| Extension point | Today | Planned |
|---|---|---|
| `discover`, `prepare` | Required; the tool supplies the command | Ready-made default operations ([#38](https://github.com/ersn-dev/ata-protocol/issues/38)) |
| `context`, `plan` | Optional tool commands | — |
| Drivers (one per side) | Required; reusable by path | Packaging and reuse across tools ([#47](https://github.com/ersn-dev/ata-protocol/issues/47)) |
| Runner | Optional | — |
| Checkers | Optional, required per check by the user's gate policy | — |
| Scenario generators | Not supported | [#46](https://github.com/ersn-dev/ata-protocol/issues/46) |
| `diagnose`, `switch` | Not supported | Under review ([#48](https://github.com/ersn-dev/ata-protocol/issues/48)) |

See [ADR-023](docs/decisions.md#adr-023) and [ADR-024](docs/decisions.md#adr-024) for the decisions behind this split, and the [specification](docs/spec/) for the standard that independent implementations can follow without Rust.

## Current results

The experiments so far use Python function execution, an existing PyO3 port from rust-anything, and multi-step HTTP applications.

| Experiment | Result |
|---|---|
| Text processing recordings | 1,053 matching rows |
| Side-effect recordings | 1,286 matching rows |
| Existing PyO3 port | 1,053 recorded and 397 hidden cases evaluated |
| Planted incorrect implementations | 11 of 12 detected, the same verdicts as rust-anything's own driver |
| Warm verification of 1,053 rows | 0.26 seconds on the author's machine |

The HTTP prototype exercises multi-step scenarios, multiple observation points, and intentional behavior changes. Tests also cover incomplete execution, fabricated observations, stale evidence, state recovery, and independent conformance.

These results establish parts of the verification infrastructure. They do not yet show that ATA improves how well coding agents migrate software; that comparison is planned ([#24](https://github.com/ersn-dev/ata-protocol/issues/24)). See [STATUS.md](docs/STATUS.md) for the full evidence.

## Limitations

- A finite set of scenarios cannot establish equivalence over every input; verification is only as good as its scenarios, observations, and comparison rules.
- The runtime is not a sandbox. A component that can read recorded baselines can fabricate matching observations.
- Hidden scenarios hide the kernel's results from the agent, not the scenarios themselves: recorded baselines and scenario inputs stay readable in the workspace until execution isolation ([#80](https://github.com/ersn-dev/ata-protocol/issues/80)) is in place.
- Several parts of the accepted standard are not implemented yet (see the tables above and [STATUS.md](docs/STATUS.md)).

ATA's goal is to make the basis and boundaries of verification explicit, not to make unconditional correctness guarantees.

## Getting started

Build with the repository's pinned Rust toolchain:

```sh
git clone https://github.com/ersn-dev/ata-protocol.git
cd ata-protocol
cargo build --locked --workspace
cargo run --bin ata -- --help
```

`ata init` enrolls the checkout in a local authority directory outside it: `$XDG_DATA_HOME/ata`, by default `~/.local/share/ata`. The signing key, pinned history head, session pin and private gate data live in its `keys/`, `heads/`, `sessions/` and `private/` directories, each under the checkout's enrollment ID (the hex SHA-256 of the canonical checkout path). A moved or cloned checkout goes through `ata recover`. If `.ata/` was deleted, `ata` refuses to start a new session at the same path and names the enrollment: restore `.ata/`, or delete that enrollment's entries to start over.

To let an MCP-capable agent drive a migration, register `ata-mcp` in its configuration:

```json
{"mcpServers": {"ata": {"command": "ata-mcp", "args": ["--repo", "/path/to/repository"]}}}
```

The MCP server exposes discovery, recording, port file listing (`ata_files`), verification, proposals, context, gate, and status. It deliberately exposes no way to approve proposals: decisions stay with the user (`ata decide`).

The full development checks also need Python, Go and Node.js: `python3 scripts/check.py`. See [AGENTS.md](AGENTS.md).

## Project layout

```text
crates/
    types/          Shared data types
    kernel/         State and verification authority
    compare/        Observation comparison
    engine/         Runner (scenario execution)
    runtime/        Runtime composition
    store-fs/       Filesystem state store
    orchestrator/   Migration and agent orchestration
    cli/            Command-line interface (ata)
    mcp/            MCP interface (ata-mcp)
    testkit/        Shared integration test fixtures

drivers/            Reusable execution drivers
tools/              Reference tools and prototype fixtures
schemas/            Shared data schemas
conformance/        Implementation-independent fixtures
conformance-js/     Independent JavaScript checks
docs/               Specification, decisions, pitfalls, and project status
```

## Contributing

The most valuable contributions often live outside this repository: a driver for a language, a scenario generator, a checker, or an *X Anything* tool built on ATA. They test whether the infrastructure really is general, which the project's own examples cannot.

Inside this repository, see [CONTRIBUTING.md](CONTRIBUTING.md) for the workflow and [AGENTS.md](AGENTS.md) for checks and invariants.

## Direction

ATA should eventually serve two very different developers with the same system: one who wants to perform a single migration without building migration tools, and one who wants to build an entirely new kind of migration tool without reinventing the infrastructure underneath it.

The model is how ecosystems such as Linux grow: a small core whose maintainers do not own every driver and use case. A Java driver written for a Java-to-Go tool should serve Java-to-Rust and Java-to-Kotlin as well; an OpenAPI scenario generator should serve any HTTP framework migration without knowing how those migrations are performed.

For many small migrations, a script and some tests are enough. ATA becomes worthwhile when the same problems recur: whether a comparison observes all relevant behavior, handles errors correctly, or silently ignores a discrepancy. Shared infrastructure turns a bug found in one integration into a regression test for all of them.

The transformations that motivate the design range from Python to Rust and Java to Go, through framework, database, and dependency upgrades, to refactors within one language. There is no predefined list of migration pairs; the project succeeds if developers use it for transformations nobody anticipated, without waiting for the core to implement them.

## License

ATA is licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE). The license does not grant rights to the "ATA" name or other trademarks.
