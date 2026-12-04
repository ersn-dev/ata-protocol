# Pitfalls

Mistakes already made in this repository, each with the rule that prevents it. Add one in the
same change whenever a mistake is worth not repeating.

## Workspace

**Declaring the planned crate graph up front broke `-D warnings`-clean builds.** Cargo warns on
unused dependencies, both per crate and in `[workspace.dependencies]`. Add a dependency in the
change whose code first uses it, following the layering table in `AGENTS.md`.
