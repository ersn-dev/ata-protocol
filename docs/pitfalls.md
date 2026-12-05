# Pitfalls

Mistakes already made in this repository, each with the rule that prevents it. Add one in the
same change whenever a mistake is worth not repeating.

## Workspace

**Declaring the planned crate graph up front broke `-D warnings`-clean builds.** Cargo warns on
unused dependencies, both per crate and in `[workspace.dependencies]`. Add a dependency in the
change whose code first uses it, following the layering table in `AGENTS.md`.

**A test binary kept another checkout's fixture path.** Tests read fixtures through
`env!("CARGO_MANIFEST_DIR")`, which is fixed when the test compiles. Building a second checkout
(a `git worktree`, a renamed clone) into the same `CARGO_TARGET_DIR` left test binaries that
Cargo did not rebuild, so they read fixtures from the other path and failed once it was gone.
Give each checkout its own target directory; after moving or renaming a checkout, run
`cargo clean -p <crate>` for the crates whose tests read fixtures.

**A commit added a crate without its `Cargo.lock` entries.** The lock change went into the next
commit, so building the first one rewrote `Cargo.lock` and CI's per-commit loop could not check
out the next commit. Commit `Cargo.lock` together with the change that adds or alters a
dependency or a workspace crate; CI's loop now forces the checkout so the next commit is still
checked.
