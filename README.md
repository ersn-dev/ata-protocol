# ATA — Anything To Anything

ATA is a general-purpose software migration toolkit built for developers, coding agents, and independent migration tools.

It provides common infrastructure for recording behavior, executing scenarios, comparing implementations, managing migrations, and verifying results against user-defined requirements. The underlying standard is independent of programming languages, technologies, and agent harnesses.

ATA is written in Rust, but the tools built on top of it do not have to be.

[Status](docs/STATUS.md) · [Specification](docs/spec/) · [Decisions](docs/decisions.md) · [Contributing](CONTRIBUTING.md)

> ATA is under active development. The reference runtime is functional, but its interfaces and supported workflows are still evolving.

## Why Anything To Anything?

The idea for ATA came from [rust-anything](https://github.com/erkamyaman/rust-anything), a tool that helps coding agents migrate software to Rust and verify that the resulting implementation preserves its behavior.

While looking at its approach, a question came up: how much of the infrastructure behind a Rust migration is actually specific to Rust?

Recording behavior, generating test cases, replaying inputs, comparing outputs, managing state, and coordinating agents are problems that appear in many kinds of migrations.

A developer migrating Java to Go needs much of the same infrastructure as someone migrating Python to Rust. The same is true for someone replacing a database, changing a web framework, or modernizing a legacy system.

Rather than building another migration tool with a different destination, ATA takes the common parts of these workflows and makes them reusable.

Hence the name: **Anything To Anything.**

The project is not intended to support every possible transformation by itself. It is intended to provide a foundation on which those transformations can be supported independently.

## What can ATA be used for?

The following are examples of transformations that motivate ATA's design:

| From | To | Motivation |
|---|---|---|
| Python | Rust | Performance |
| Java | Go | Deployment and portability |
| JavaScript | TypeScript | Type safety |
| Express | FastAPI | Framework migration |
| Pandas | Polars | Data processing performance |
| Oracle | PostgreSQL | Database modernization |
| WPF | React | Desktop to web |
| Solidity | Move | Smart contract modernization |
| RSA | Post-quantum cryptography | Security |
| CUDA | WebGPU | Compute portability |
| Unity | Godot | Game engine migration |
| Terraform | Pulumi | Infrastructure management |
| English code identifiers | Turkish code identifiers | Localization |
| Existing implementation | Refactored implementation | Maintainability |
| Old dependency version | New dependency version | Upgrades |

These are not supported integrations listed in a compatibility matrix. Some are relatively straightforward to express with existing capabilities; others will require additional execution, observation, or verification mechanisms.

There is no predefined list of migration pairs in ATA's architecture.

## How it works

A typical migration involves two implementations: an original and a port.

ATA runs scenarios against the original, records the relevant observations, and uses them to evaluate the port. The observations can include return values, errors, mutations, output, or other effects exposed by an execution driver.

```text
                    Scenarios
                   /         \
                  v           v
              Original       Port
                  |           |
                  v           v
               Baseline   Observations
                  |           |
                  +-----+-----+
                        |
                Migration contract
                        |
                    Comparison
                        |
                Verification gate
```

The actual transformation is performed by an agent, a developer, or a specialized tool.

When a discrepancy is found, the agent can use the resulting evidence to investigate the problem and try again. ATA maintains the migration state and evaluates whether the requirements have been satisfied.

### An example

Suppose we are migrating a Python function to C#.

One of its behaviors is Python's rounding convention:

```python
round(2.5)  # 2
round(3.5)  # 4
```

An implementation that uses a different midpoint rounding strategy may compile successfully and pass ordinary tests, while still producing different results for certain inputs.

A recorded scenario containing those inputs would expose the difference:

| Input | Original | Port | Result |
|---|---:|---:|---|
| 2.4 | 2 | 2 | Match |
| 2.5 | 2 | 3 | Mismatch |
| 3.5 | 4 | 4 | Match |

This is a small illustrative example. In a real application, discrepancies can involve database state, Unicode handling, serialization, error semantics, filesystem changes, or interactions between multiple operations.

The mechanism for evaluating them should not have to be reinvented for every language pair.

## Features

The project is organized around the following capabilities:

- **Recording and replay.** Capture observations from an original implementation and evaluate a target against the same scenarios.
- **Execution drivers.** Support different languages and execution shapes without introducing their semantics into the kernel.
- **Scenario management.** Work with recorded, supplied, and generated inputs through a common representation.
- **Migration contracts.** Express which behaviors should be preserved and which changes are intentional.
- **Verification.** Evaluate completeness, comparison results, contract requirements, evidence freshness, user-approved gate policies, kernel-private held-out partitioning, and manifest-configured external verifiers before accepting a migration.
- **Migration state.** Maintain baselines, decisions, revisions, and verification status across sessions.
- **Agent integration.** Provide CLI and MCP interfaces, along with orchestration for external coding agents.
- **Extensibility.** Allow independent tools and reusable components to participate without a language-specific SDK.
- **Conformance.** Define shared behavior through schemas and implementation-independent fixtures.

Some of these capabilities are implemented in the reference runtime; others are partially implemented or defined in the standard. See [STATUS.md](docs/STATUS.md) for the distinction.

## Using ATA

There are several ways to work with ATA. They use the same underlying architecture.

### One-off migrations

You should not need a dedicated Python-to-C# migration product just because you want to migrate one application.

The intended ad-hoc workflow allows an agent to configure ATA's existing capabilities, write whatever small adapters are missing, and carry out the migration.

The resulting configuration and scripts can remain local to that project. If they turn out to be useful elsewhere, they can be developed into a reusable tool later.

A permanent integration is not a prerequisite for a single migration.

### Building a migration tool

Suppose you want to build something like Go Anything.

There are problems that are specific to your tool:

- Understanding the source language.
- Mapping types and interfaces to Go.
- Choosing appropriate Go implementations.
- Handling language-specific differences.
- Providing migration strategies and guidance.

There are also problems that other migration tools have already encountered.

ATA is intended to handle the latter as far as possible, leaving you to concentrate on the former.

Your tool can live in its own repository, have its own dependencies, and provide its own user experience.

It does not have to become part of ATA's source tree.

### Integrating an existing tool

An existing migration tool does not have to adopt the entire ATA workflow.

Individual capabilities are accessible through shared interfaces. A tool may reuse execution infrastructure, recording, comparison, or verification without replacing the rest of its implementation.

### Building reusable components

You do not need to build an entire migration tool to contribute something useful.

A driver for a programming language, a generator for OpenAPI requests, or an observer for filesystem changes may be useful across several otherwise unrelated migrations.

## Architecture

ATA has two main architectural responsibilities:

1. Provide reusable migration infrastructure.
2. Maintain a controlled verification boundary.

The distinction is important. Supporting a new programming language should not require changing the rules by which evidence is evaluated.

```text
    Migration tools             Agents and harnesses
           |                            |
           +------------+---------------+
                        |
                  ATA interfaces
                        |
    +-----------------------------------------+
    |                  ATA                    |
    |                                         |
    |  Discovery, recording, scenario engine  |
    |  Execution, comparison, orchestration   |
    |                                         |
    |       +-------------------------+       |
    |       |   Verification kernel   |       |
    |       |                         |       |
    |       |   State                 |       |
    |       |   Contracts             |       |
    |       |   Evidence evaluation   |       |
    |       |   Gate and status       |       |
    |       +-------------------------+       |
    +-----------------------------------------+
                        |
              Independent components
                        |
      +---------+-------+-------+---------+
      |         |               |         |
    Drivers   Codecs        Generators  Verifiers
```

This diagram describes responsibilities, not a required physical module hierarchy.

The kernel works with scenarios, observations, contracts, and evidence. It has no knowledge of Python, Rust, HTTP, SQL, or any specific migration strategy.

Technology-specific behavior lives outside the kernel.

Tools may contribute observations and additional evidence, but they cannot directly mark a migration as verified, approve contract changes, or override a mismatch found by the kernel.

Here, a closed kernel refers to its authority boundary, not the visibility of its source code.

See [ADR-023](docs/decisions.md#adr-023) and [ADR-024](docs/decisions.md#adr-024) for the architectural decisions.

## Extending ATA

One of the ideas behind ATA is borrowed from the way projects such as Linux grow.

A relatively small set of maintainers should not be responsible for every application, driver, and use case in an ecosystem. Independent developers should be able to introduce capabilities that the original developers did not anticipate.

For ATA, this means keeping the common infrastructure independent of the technologies that use it.

Consider a Java execution driver:

```text
                        Java driver
                             |
           +-----------------+-----------------+
           |                 |                 |
       Java to Go       Java to Rust      Java to Kotlin
```

A developer building a Java-to-Go migration tool could contribute a driver that other Java-related migrations subsequently reuse.

Now consider an OpenAPI scenario generator:

```text
                  OpenAPI scenario generator
                             |
           +-----------------+-----------------+
           |                 |                 |
     Express/FastAPI     Django/Go        Spring/.NET
```

That generator does not need to understand how any of those migrations are performed. Its job is to produce useful request scenarios.

The two contributions are independent, but they can become part of the same workflow.

This is how we would like ATA to grow: not by adding every possible migration to the core, but by increasing what independent tools can accomplish with shared components.

### Tools

An ATA tool is defined by a manifest, rather than a particular programming language, class hierarchy, or package structure.

A tool may consist of configuration alone where suitable implementations exist, or it may provide its own operation commands and components.

The following is an excerpt from the existing `textkit-pyo3` tool:

```json
{
  "schema": "urn:ata-protocol:schema:manifest:0",
  "name": "textkit-pyo3",
  "version": "0.1.0",
  "operations": {
    "discover": {
      "mode": "own",
      "command": ["python3", "discover.py"]
    },
    "prepare": {
      "mode": "own",
      "command": ["python3", "prepare.py"]
    }
  }
}
```

The complete manifest also defines the execution drivers, their configuration, scenario inputs, and relevant files.

Operation commands receive JSON on standard input and return JSON on standard output. Persistent execution drivers use a JSON-RPC interface.

The scripts do not have to import ATA or link against its Rust implementation.

The tool model defines three ways to provide an operation:

| Mode | Description |
|---|---|
| `default` | Select an existing implementation. |
| `refine` | Adapt an existing implementation's output. |
| `own` | Provide a custom implementation. |

The intention is to make configuration the normal path and custom code the path for requirements that are not already covered. Implementation support for these modes is still evolving.

See the [tool specification](docs/spec/tool-protocol.md) and the existing [`tools/`](tools/) directory.

### Components

Some examples of components that could be developed independently:

| Component | Example |
|---|---|
| Driver | Execute Java methods or CLI programs. |
| Generator | Produce scenarios from OpenAPI, existing tests, or fuzzing. |
| Observer | Capture database state, files, network effects, or UI state. |
| Codec | Represent domain-specific values in a common format. |
| Verifier | Check a security property or an additional requirement. |
| Agent integration | Connect an existing coding-agent workflow to ATA. |
| Review tool | Display migration evidence in a pull request. |

These are examples of responsibilities, not a fixed extension taxonomy.

New components should be introduced where they solve a concrete problem. Not every tool needs one of each, and not every component boundary needs to become part of the public standard.

## Migration contracts

Preserving every behavior is not always desirable.

If a migration is intended to fix a bug, an exact comparison with the original may reject the correct implementation.

For example, suppose an API returns HTTP 500 for invalid input. During a framework migration, we want to change this to HTTP 422 without affecting unrelated behavior.

| Scenario | Original | Expected | Port |
|---|---|---|---|
| Valid request | 200 | Preserve | 200 |
| Invalid input | 500 | 422 | 422 |
| Missing resource | 404 | Preserve | 200 |

The second row is an intentional improvement. The third is a regression.

ATA represents this distinction in a migration contract.

| Category | Meaning |
|---|---|
| `preserve` | Match the original behavior. |
| `may-differ` | Permit a defined difference. |
| `must-change` | Satisfy a new expectation for existing behavior. |
| `out-of-scope` | Exclude behavior from the verification claim. |
| `new-requirement` | Satisfy a requirement without an original baseline. |

Contracts are approved by the user. Agents and tools may propose changes, but they cannot authorize them.

The current runtime supports all five categories (`preserve`, `may-differ`, `must-change`, `out-of-scope`, and baseline-free `new-requirement`).

## Why not write a migration script?

For many small migrations, a script and some tests are perfectly adequate.

ATA becomes interesting when the same engineering problems appear repeatedly.

A comparison script may be easy to generate, but it is less obvious whether that script observes all the relevant behavior, handles errors correctly, or silently ignores a discrepancy.

These problems tend to recur across independent migration tools.

With shared infrastructure, a bug found in one integration can become a regression test that benefits others. A reusable scenario generator can be improved without changing every tool that uses it. Verification semantics can be tested separately from the code being migrated.

This is one of the main reasons for developing ATA.

We also intend to evaluate this premise experimentally by comparing migrations performed by:

- An ordinary coding agent.
- An agent writing its own differential testing scripts.
- An agent using ATA.

The results of these experiments will help determine which capabilities are worth providing and which are better left to the agent.

## The ATA standard

The reference implementation and the standard are separate things.

The runtime provides an integrated migration workflow. The standard describes the common formats, operation contracts, and verification semantics through which independent implementations can work together.

A developer should be able to write an ATA-compatible component without using Rust or depending on the reference implementation's internal architecture.

The standard also makes it possible to develop independent implementations, evidence consumers, and integrations.

MCP is one way for agents to access ATA. It is not a requirement for implementing the migration protocol.

The standard is currently evolving. Interfaces should not be assumed stable merely because they are documented.

See [`schemas/`](schemas/), [`conformance/`](conformance/), and the [decision records](docs/decisions.md).

## Current results

The initial experiments use Python function execution, an existing PyO3 port from rust-anything, and multi-step HTTP applications.

| Experiment | Result |
|---|---|
| Text processing recordings | 1,053 matching rows |
| Side-effect recordings | 1,286 matching rows |
| Existing PyO3 port | 1,053 recorded and 397 held-out cases evaluated |
| Planted incorrect implementations | 11 of 12 detected |
| Warm verification of 1,053 rows | 0.26 seconds |

The incorrect implementation verdicts matched those of rust-anything's own verification driver, including the incorrect implementation that neither detected.

The timing was measured on the author's machine and is not intended as a general performance benchmark.

The HTTP prototype exercises multi-step scenarios, multiple observation points, and intentional behavior changes.

There are also tests for incomplete execution, fabricated observations, stale evidence, state recovery, and independent conformance.

These experiments establish parts of the verification infrastructure. They do not yet establish that ATA improves the overall migration performance of coding agents.

See [STATUS.md](docs/STATUS.md) for the full results and limitations.

## Limitations

ATA cannot establish equivalence over every possible input from a finite collection of scenarios.

The quality of verification depends on the quality of the scenarios, observations, execution components, and comparison rules.

The current runtime does not provide security isolation. A component that can access recorded baselines may fabricate matching observations.

In addition, several parts of the accepted standard are not implemented yet, and turnkey ad-hoc migration workflows are still under development.

ATA's goal is to make the basis and boundaries of verification explicit, not to make unconditional correctness guarantees.

## Building from source

The repository currently contains the reference runtime and experimental integrations.

```sh
git clone https://github.com/ersn-dev/ata-protocol.git
cd ata-protocol
cargo build --locked --workspace
```

Use the repository's pinned Rust toolchain.

To inspect the CLI:

```sh
cargo run --bin ata -- --help
```

The CLI provides commands for initializing sessions, discovering migration units, recording baselines, scaffolding ports, verifying implementations, proposing contract and gate-policy changes, and invoking external agents.

Configured source and target tool bindings are required to run a migration.

Python and Node.js are also required for the complete development checks:

```sh
python3 scripts/check.py
```

See [AGENTS.md](AGENTS.md) for development requirements.

## Project layout

```text
crates/
    types/          Shared data types
    kernel/         State and verification authority
    compare/        Observation comparison
    engine/         Scenario execution
    runtime/        Runtime composition
    store-fs/       Filesystem state store
    orchestrator/   Migration and agent orchestration
    cli/            Command-line interface
    mcp/            MCP interface
    testkit/        Shared integration test fixtures

drivers/            Reusable execution drivers
tools/              Reference tool implementations
schemas/            Shared data schemas
conformance/        Implementation-independent fixtures
conformance-js/     Independent JavaScript checks
docs/               Specification, decisions, pitfalls, and project status
```

## Contributing

There are two ways to contribute to the project.

You can improve ATA itself, or you can build something that uses ATA.

The latter is particularly important. A general-purpose migration toolkit cannot be designed adequately using only the examples its own developers think of.

If you are interested in a particular technology, consider what it would take to migrate an existing application into or away from that technology.

Perhaps the missing piece is a driver, a scenario generator, a different observation mechanism, or a way of expressing an intentional behavior change.

Those contributions are useful even if they never become complete migration products.

The open stress-test issues and [STATUS.md](docs/STATUS.md) describe some of the transformations being investigated and the architectural questions behind them.

For changes to the reference implementation, read [AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](CONTRIBUTING.md).

## Where this is going

ATA should eventually be useful in two very different situations:

A developer who wants to perform one migration and has no interest in building migration tools.

A developer who wants to build an entirely new kind of migration tool and does not want to reinvent the infrastructure underneath it.

Both should be able to work with the same system.

We do not know what all of those tools will look like yet. That is part of the reason for making the architecture extensible and the standard independent.

The project will be successful if developers can use it for transformations that we never anticipated, without needing us to implement those transformations ourselves.

## License

ATA is licensed under the [Apache License, Version 2.0](LICENSE). See [NOTICE](NOTICE). The license does not grant rights to the "ATA" name or other trademarks.
