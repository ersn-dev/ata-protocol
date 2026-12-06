# Architecture stress tests

These migrations are probes of ATA's shared infrastructure and verification model, not
product compatibility promises or a list of built-in drivers to ship. Keep technology
semantics in the tool. Reuse existing commands, scenario and evidence formats, and the user
decision channel before proposing a new public format or execution mechanism.

| Migration | What the probe stresses |
| --- | --- |
| Python → Rust | Function behaviour, type mapping and bridge calls (P0/P1a); errors, mutable arguments and side effects for the planned P1b expansion |
| JavaScript → TypeScript | Type-level improvements that must not change runtime behaviour |
| Pandas → Polars | DataFrame shape, order, nulls and numerical comparison |
| Express → FastAPI | Stateful HTTP; routes, authentication, validation and observable response behaviour |
| WPF → React | Desktop-to-web workflows, accessibility, persistence and different execution environments |
| Solidity → Move | Transaction outcomes, events, resource ownership and state invariants rather than identical representation |
| Oracle → PostgreSQL | SQL and transaction semantics, ordering guarantees and persisted database state |
| CUDA → WebGPU | Numeric tolerance, device-dependent execution and separately measured performance |
| Unity → Godot | Scenes, physics, timing and game-state transitions |
| Terraform → Pulumi | Deployment plans, resource identity and resulting infrastructure state |
| Excel VBA → Python | Spreadsheet formulas, recalculation and automation effects |
| Monolith → Microservices | Observable distributed behaviour under failures, reordering and retries |

## WPF → React probe

On a Windows host with the prerequisites, launch the source, enter a customer name, submit it,
check the resulting list, restart the application and check that the record persisted. The
source tool may use Windows UI Automation; the port tool may use browser automation. Use
explicit observation points, not a single function wrapper. Relevant captures include UI and
accessibility state, application or database state, validation errors and persistence. Visual
comparison is separate evidence; do not equate pixel identity with behaviour. Approve
intentional changes explicitly and report unobserved behaviour rather than treating it as a
match. The host must meet the runtime's Windows support criteria before this probe; it does
not imply that WPF itself can execute on macOS or Linux.

## What every probe records

Before running, freeze the architectural hypothesis, the scenarios and the passing and
failing conditions. Report the migration code and integration code separately; count the
concepts the developer had to learn, capabilities reused unchanged, tool-local extensions,
new public contracts and ATA changes. Record verification outcomes, coverage gaps, negative
controls, performance where relevant, and any temporary adapter that could hide a mismatch.
If a probe needs technology-specific logic in the kernel, treat that as a design finding, not
permission to add a special case. A successful probe neither certifies every implementation
of that technology nor transfers gate authority to an external tool.
