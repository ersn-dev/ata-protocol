# ADR-025: Tool protocol, configuration and session scope

- Status: Accepted; revision proposed
- Proposed revision: 2026-12-06 (vision alignment); awaiting approval
- Date: 2026-12-05

## Context

Under ADR-003 the kernel talked to separate source and target roles. Two roles in one process
form no trust boundary, and source analysis often depends on the target, so the separation
bought neither safety nor real N+M reuse. Separately, a protocol plus a collection of components
leaves tool authors to learn and assemble everything themselves.

## Decision

- **A tool is a logical unit defined by a manifest**, not a process. Its components may be
  separate programs in any language on any platform; ATA only runs the commands the manifest
  names.
- **Tool operations:** `discover` and `prepare` are required; `context`, `diagnose`, `plan` and
  `switch` are optional. An operation belongs to the protocol only if something other than the
  tool must call it or consume its output at a predictable point; type mapping, bridge
  generation and strategy stay inside the tool. Operations receive the session's other side, so
  target-specific analysis is legitimate.
- **Start with shipped capabilities and configuration.** Use `default` to select the supplied
  implementation for an operation, `refine` to adjust its output (including declarative
  refinements such as `append: context.md`), or `own` when the tool needs to implement it.
  Existing tools can use the same boundaries without adopting the shipped workflow.
- **Operation as command:** a tool operation is a command reading JSON on stdin and writing JSON
  on stdout; no JSON-RPC server or SDK is required. Persistent driver connections still
  use JSON-RPC (ADR-002; proposed ADR-018 specifies the manifest and wire details).
- **Configure only what the migration needs.** A manifest can select what runs a scenario
  on each side, contributes scenarios or supplies additional checks. Drivers, generators,
  verifiers, codecs and observers describe what those implementations do, not architectural
  categories a tool must fill. An implementation interprets its own configuration; ATA
  standardizes only shared settings at evidence boundaries, such as selecting value conversion
  or declaring observations. There is no universal hook system.
- **Session scope:** composition is built per tool and per session from that tool's manifest;
  components run as that session's processes, so one tool's extensions never affect another's.
  Scope separates behavior, not privilege: it is not security isolation.
- **Dependencies:** the tool prepares its own environment with its own package manager and lock
  files. ATA resolves nothing and installs nothing: it checks that commands exist and report the
  expected identity, and binds evidence to the digests of every file named in the manifest
  and the tool's lock files. A change to a bound input invalidates the verdict.
- **Missing components are refused explicitly** before work starts; there is no generic
  fallback that would make an unsupported migration look supported.
- **Standard versus runtime:** the shared manifest and protocol contracts are standard;
  defaults, shortcuts and templates are shipped capabilities. Defaults are addressed by
  command or path, never by names built into one runtime.
- **Agent context** travels as a structured envelope (unit, phase, status, items with severity,
  category, location, artifacts) with free text and namespaced data for the agent. Tool
  suggestions carry no authority.

## Why

Configuration should cover ordinary migrations without requiring an author to assemble
an extension stack. Reuse and replace capabilities through the same boundaries when needed.

## Rejected alternatives

- Source and target roles as the integration unit (ADR-003): no trust gain, and it forces
  target-blind source analysis.
- A language-specific SDK or framework: ties tools to one language and inverts control.
- An ATA package manager, registry or lock file: duplicates every ecosystem's tooling.
- One extension type per need: a framework in disguise.

## Consequences

- ADR-003 is superseded; `context` replaces ADR-014's hint packs. ADR-018 specifies the
  shared interfaces without prescribing an internal layout.
- Prioritize common capabilities that do not depend on a language or technology. The Python
  function driver and its codecs are reusable reference implementations, not a commitment
  for ATA to write or maintain equivalents for every language. Language-specific
  implementations can be developed, shared and reused independently.
