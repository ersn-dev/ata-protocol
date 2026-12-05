# ADR-025: Tool protocol, default composition and plugin scope

- Status: Accepted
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
- **Evidence components:** drivers (scenario to observations; one per side), scenario
  generators, verifiers. A tool ships its own or points to shared ones.
- **Default / refine / own** per operation: use the runtime's default component, receive the
  default's output and return a modified one, or implement the operation alone.
- **Operation as command:** a tool operation is a command reading JSON on stdin and writing JSON
  on stdout; no JSON-RPC server, no SDK. Long-lived JSON-RPC remains for drivers. Some
  refinements need no code (`append: context.md`).
- **Component slots:** each component defines its own local extension points (codecs,
  observers, translators, environments) in its own documentation; the manifest passes their
  configuration through. ATA standardizes only slots shared across languages that affect
  evidence (value codecs, observation names). There is no universal hook system.
- **Plugin scope:** composition is built per tool and per session from that tool's manifest;
  components run as that session's processes, so one tool's extensions never affect another's.
  Scope separates behavior, not privilege: it is not security isolation.
- **Dependencies:** the tool prepares its own environment with its own package manager and lock
  files. ATA resolves nothing and installs nothing: it checks that commands exist and report the
  expected identity, and binds evidence to the digests of every file named in the manifest
  (drivers, codecs, translators, scripts, scenarios, policies, contract) and of the tool's lock
  files. A change to any of them invalidates the verdict.
- **Missing components are refused explicitly** before work starts; there is no generic
  fallback that would make an unsupported migration look supported.
- **Standard versus runtime:** operation semantics, the manifest core and component contracts
  are standard; the defaults that ship, shortcuts and templates are the runtime's. Defaults are
  addressed by command or path, never by names built into one runtime.
- **Agent context** travels as a structured envelope (unit, phase, status, items with severity,
  category, location, artifacts) with free text and namespaced data for the agent. Tool
  suggestions carry no authority.

## Why

The tool author's normal path is the default composition plus code specific to their migration;
protocol-first integration of an existing tool remains possible and gets the same engines,
because defaults live in the runtime rather than in a library.

## Rejected alternatives

- Source and target roles as the integration unit (ADR-003): no trust gain, and it forces
  target-blind source analysis.
- A language-specific SDK or framework: ties tools to one language and inverts control.
- An ATA package manager, registry or lock file: duplicates every ecosystem's tooling.
- One extension type per need: a framework in disguise.

## Consequences

- ADR-003 is superseded; ADR-014's hint packs become the `context` operation; ADR-018 is
  rewritten around tool operations, drivers and components.
- The first shared components (a Python function driver, a process driver) determine the real
  workload more than any composition mechanism, and ATA must write them first.
