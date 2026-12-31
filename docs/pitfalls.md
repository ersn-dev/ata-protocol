# Pitfalls

Mistakes already made in this repository, each with the rule that prevents it. Add one in the
same change whenever a mistake is worth not repeating.

## Secrets

**Published seeds gave away the hidden inputs.** Sealed scenarios carried their producer seed as
provenance, and all of them came from one number stream started from the clock. Two revealed
ones were enough to compute the rest. Take anything an agent must not know from operating-system
randomness, and never publish a value from which it can be computed.

## Trust

**An event that nobody could trust decided which programs ran.** After a recovery the pinned copy of
the tool came from the untrusted part of the log, with a warning in the answer of the command that
had already run it. Take what runs only from the trusted history, and ask the person first.

**The recovery screen showed one file and another one ran.** A pinned copy listed a second
`ata-manifest.json` among its files, which overwrote the manifest that had been read for the screen.
Show a person what was loaded to run, and write a file of a copy only where nothing is yet.

**An automatic type-only rule would have checked nothing.** A rule that compares only the type was
to be proposed for any value that changes on every run, a whole output included, where every value
of the type passes. A decision mode can accept a proposal at once, so no person would have seen it
first. Never propose a rule that leaves no check behind.

## Drivers

**Deep JSON killed a driver and left its service running.** A recursive parser overflowed the stack
on deeply nested JSON. The driver aborted, so nothing stopped the service it had started. Never
recurse without a bound on data from a program under test; nothing cleans up after an abort.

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
dependency or workspace crate. Commits with `scripts/check.py` must pass with `--locked`.
When bisecting commits that predate that script, use their historical checks without
`--locked`; do not rewrite the commits or move the evidence tags to repair their lockfiles.

**Platform-specific process code went untested on macOS and Windows.** CI runs only `core`
there, which runs host and runtime tests only as filtered by `CORE_FILTERED` in
`scripts/check.py`.
A `ProcessTree` bug (Darwin's `killpg` returns `EPERM` for a group holding only the exited
direct child) surfaced only once the `prerequisite::` tests joined that filter. Add every test
module that spawns processes or resolves executables to `CORE_FILTERED`.

**A closed pipe was taken for an exited child.** While a process exits, Darwin closes its
descriptors and refuses to signal its group (`EPERM`) before `waitid` reports the exit, so
`ProcessTree::terminate` failed at random right after reading a child's output to its end. A
closed pipe or a refused signal does not prove an exit: wait for the exit without reaping
(`NOWAIT`), and only then decide what the refusal means.

**A killed driver left its programs running.** Every launched command gets its own process group, so
killing the group of a driver did not reach the service that the driver had started, and no drop
handler runs in a process that is killed or aborts. Whatever must be cleaned up after a sudden end
belongs to another process.

## Tests

**A test of the history read one that was not trusted.** It named the default data folder as an
authority directory, found no key there, and still passed, because an untrusted history holds no
decisions to complain about. When a test says that a history is fine, check that it is trusted.

**A test for leaks failed by chance.** It looked for the digits of a hidden result anywhere in an
answer. A time (`…927099916Z` holds `999`) and another output (`2100007` holds `100007`) had them
too, about once in 140 runs, and the check of every single commit made that a frequent failure.
Look for a secret as a whole value, and leave out what changes in every run, such as times.

**A made input used up the memory of the machine.** ATA varies numbers up to 2147483647, and a test
program built a list as long as its argument. The system then killed the terminal that ran the
tests. Programs in fixtures must refuse sizes that are far larger than what the tests need.
