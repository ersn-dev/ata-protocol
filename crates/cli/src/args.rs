//! Clap definitions of every `ata` subcommand, flag and long-help text.

use std::{ffi::OsString, path::PathBuf};

use clap::{
    Arg, ArgAction, ArgGroup, CommandFactory as _, FromArgMatches as _, Parser, Subcommand,
    ValueEnum,
};

const ATA_HELP: &str = "\
Without setup:
  ata diff \"python3 old.py\" \"node new.js\" --samples DIR

Workflow:
  ata                   show how the migration stands and what to do next
  ata start --old \"python3 src/old.py\" --new \"port/app\" --inputs FILE
                        record the old program and show how to go on
  ata diff              compare the new program with it, after each part
  # An agent can do the same through ata-mcp
  ata --final           run the final behavior check and print the report

Agents using ata, and tool authors: see
  https://github.com/ersn-dev/ata-protocol/blob/main/docs/agents.md";

const ATA_HELP_TEMPLATE: &str = "\
{before-help}{about-with-newline}
{usage-heading} {usage}

Without a command, ata shows how the migration in this folder stands and what to
do next. It runs no program and changes nothing.

Setup & Recording:
  start          Connect an old and a new program and record the old one
  add            Record more inputs, or save a generator of inputs for ata diff
  inputs         List the recorded inputs, without those that are kept secret

Verification:
  --final        Run the final behavior check and print the report
  diff           Run two programs on the same inputs and show where they differ

Review & Trust:
  propose        Propose a migration contract or gate policy for review
  remove-inputs  Propose to remove recorded inputs from a unit
  decide         Approve or reject proposals, or set the decision mode
  recover        Interactively authorize a new trusted history suffix
  --show-hidden  Show a person the hidden inputs and results of the last check
  help           Print this message or the help of the given subcommand(s)

Options:
      --project <PROJECT>  Project root [default: .]
      --json               Emit the result as canonical JSON
  -h, --help               Print help (see a summary with '-h')
  -V, --version            Print version

Advanced:
  reproduce                Reproduce a baseline on the original side (CI / separate env)
  snapshot                 Replace the session's pinned tool snapshot (in a terminal)
      --authority <AUTHORITY>  Local authority directory outside `.ata/` (overrides `ATA_AUTHORITY_DIR`)
      --env <ENV>              Where `--final` runs the new program (`local` or `separate`)

{after-help}";

pub(crate) const DIFF_HELP: &str = "\
Examples:
  ata diff
  ata diff \"python3 old.py\" \"node new.js\" --samples tests/fixtures/

After ata start, ata diff alone is enough. It builds the new program and runs
both on the recorded inputs, with the commands and options that ata start was
given. Options given here count for this run only. Inputs that are kept secret
for the final check are never run or shown. To add inputs: ata add FILE. The
answer is kept in .ata/work/last-diff.json.

In a migration set up with --manifest, ata diff [PART] runs the new
program as the manifest says, for example as an HTTP service or as function
calls, and compares it with what was recorded, by the rules that are approved.
It shows the steps of an input for each kind of difference. The options and
marks below are only for two commands there.

OLD and NEW are commands. They run directly, without a shell. Quotes keep a
word together. They get your environment, except XDG_DATA_HOME and
ATA_AUTHORITY_DIR, which ATA removes.

The programs run in copies of the project folder, so no run sees what another
one left, and nothing is left in the project. The files they change are compared
byte by byte and shown as in git status: M stock.db, D old.txt, A out/new.txt.
Where other bytes can mean the same, compare what a command shows of the file;
{} stands for it, and * in its name for anything:
  --read-with \"stock.db=sqlite3 {} .dump\" --read-with \"*.json=jq -S . {}\"
Leave a log or cache out with --ignore-file PATH. Changes in .git, .venv, node_modules, __pycache__ and the
caches of common tools never count.

This is no sandbox: a program still reaches everything by its full path. So use
paths from the project folder, and full ones only for what is outside of it.
When the project folder itself changed during the runs, the answer names the
files and does not say that there is no difference.

--samples gives every file in the folder and its subfolders on stdin.
--inputs reads one JSON object per line; - reads the lines from stdin. Both are
found from the current folder, also with --project:
  {\"args\": [\"--sum\", \"1\", \"2\"]}
  {\"args\": [], \"stdin\": \"text\\n\", \"env\": {\"LANG\": \"C\"}}
  {\"args\": [\"eval\", \"rules.txt\"], \"files\": {\"rules.txt\": \"...\"}}
Write stdin or file content that is not UTF-8 as {\"$bytes\": \"<base64>\"}.
Per-input `files` are copied into the run folder before each run.

ATA auto-varies data values by default (numbers, option values, stdin and
per-input file contents) while keeping structural tokens fixed (flag names,
subcommands and paths matching per-input `files`). When inputs have variable
values, ATA also makes 100 extra inputs from them; --extra 300 makes 300, and
--extra 0 runs only the given inputs. For the first groups of differences ATA
then looks for a smaller input. No difference is not proof: a limit such as
2000 may never be tried, so give inputs at such limits yourself.

Optional marks override auto-vary for a single value (the programs really run,
and ATA cannot know which values are dangerous):
  {\"args\": [\"round\", {\"fixed\": \"1\"}, {\"vary\": \"2.5\"}]}
  {\"args\": [{\"vary\": \"--size=10\"}], \"stdin\": {\"fixed\": \"a 1\\nb 2\\n\"}}
{\"fixed\": ...} locks a value so ATA never changes it; {\"vary\": ...} lets
ATA vary a value it would otherwise keep fixed. Before allowing a value to
vary, ask: could 0, an empty text or the number of another record here delete,
overwrite or send something? Then mark it `fixed`. An option itself cannot be
marked, only its value. The answer names what was never changed.

With --samples, non-empty sample contents auto-vary by default; use --extra 0
to run only the given samples unchanged.

stdout, stderr and the exit code are compared exactly, up to 4 MiB each. Error
texts often differ between languages: with --ignore-stderr they do not count,
and the answer says on how many inputs they differed.
Exit codes: 0 no difference found, 1 difference found, 2 could not check.";

pub(crate) const START_HELP: &str = "\
Example:
  ata start --old \"python3 src/old.py\" --new \"port/target/release/app\" \\
    --build \"cargo build --release\" --shared data --inputs inputs.jsonl

Runs the old program on the inputs and records what it does: stdout, stderr,
the exit code and every file it changes. The final check, ata --final, runs the
new program on the same inputs. Run ata start again at any time: it goes on from
where it stopped, and inputs that are known change nothing.

COMMAND runs directly from the project folder, without a shell; quotes keep a
word together. --build runs in the folder of the new program.

The folders come from the commands: src is the old program and port the new one
here. When a command does not show it, as with npm start, ata start stops and
asks for --old-dir or --new-dir. The two must not overlap, because the new
program never gets the old one. Neither gets any other file of the project:
name what both read with --shared, and variables besides PATH with --pass-env.
A warning names files that they do not get although the old program's text names
them, and the command that shares them.
When the old program fails on every input because of a file or variable that is
missing, the answer names it, and nothing is set up.

--inputs reads one JSON object per line; - reads the lines from stdin.
--samples gives every file in the folder and its subfolders on stdin.
  {\"args\": [\"--sum\", \"1\", \"2\"]}
  {\"args\": [], \"stdin\": \"text\\n\", \"env\": {\"LANG\": \"C\"}}
  {\"args\": [\"eval\", \"rules.txt\"], \"files\": {\"rules.txt\": \"...\"}}
  {\"args\": [\"round\", {\"fixed\": \"1\"}, {\"vary\": \"2.5\"}]}
Data values auto-vary by default; optional {\"fixed\": ...} and {\"vary\": ...}
override auto-vary (ata diff --help explains them).

For an HTTP service, function calls or several steps, write a manifest and give
it with --manifest (a project-relative path or a shared manifest name from
ATA_MANIFEST_PATH / ~/.config/ata/manifests/), and the folder of the new program
with --workspace. The old program runs on the inputs in the scenario pools that
the manifest names. A pool file may be empty: --inputs then gives the first
inputs, and later more, as scenario bodies (ata add --help shows some). They are
recorded like with ata add, and the pool file stays as it is. Name the part with
--part when the manifest has several:
  ata start --manifest tool/ata-manifest.json --workspace port --inputs FILE

--ignore-file, --read-with and --ignore-stderr apply to ata diff at once and open
a contract proposal for the final check; the final check still counts those bytes
until you accept the proposal.

One folder holds one migration. To change the commands or options (--old, --new,
--build, --shared, --pass-env, --timeout-seconds, --memory-mb) while keeping the same old and
new folders, run ata start --again with the updated setup: a change of the new
side takes effect at once and makes earlier final checks stale; a change of the
old side or shared files records again and asks for a decision before new
results count. When the old program or a shared file changes on disk, restore
it, or run ata start --again to record it again.

Writes ata/ata-manifest.json and ata/inputs.jsonl for the two commands, its records
in .ata, and one line in AGENTS.md. When the commands, the inputs or the old
program do not work, it writes none of them.

--json prints the same answer as one JSON object: session, created, folders (old,
new, shared), variables, recording, units, diff (what is kept for ata diff),
warnings, guide, next and more. An error is {\"code\", \"message\"} on stderr. The
form may still change.
Exit codes: 0 everything is recorded, 2 something is not.";

pub(crate) const ADD_HELP: &str = "\
Examples:
  ata add more.jsonl
  ata add \"python3 more.py\" --as generator
  ata add --record -- pytest tests/api_test.py
  ata add --record --out captured.jsonl --upstream http://127.0.0.1:3000

FILE holds one JSON object per line; - reads the lines from stdin:
  {\"args\": [\"--sum\", \"1\", \"2\"]}
  {\"args\": [\"eval\", \"rules.txt\"], \"files\": {\"rules.txt\": \"...\"}}
  {\"args\": [\"round\", {\"fixed\": \"1\"}, {\"vary\": \"2.5\"}], \"stdin\": \"text\\n\"}
Data values auto-vary by default; optional {\"fixed\": ...} and {\"vary\": ...}
override auto-vary (ata diff --help explains them). The old program runs on
every new input, and ata diff and the final check use them from then on. An
input that is known is not recorded again, but its marks are kept.

A line can also be a scenario body; a migration set up with --manifest
takes only these. ATA computes the id. A body has steps, which run in order, and
points: after which step (counted from 0) to look, and at what. Actions, inputs
and components are those of the driver in the manifest. A run of a command, a
request to an HTTP service and a call of a Python function, each on one line:
  {\"steps\":[{\"action\":\"run\",\"input\":{\"$map\":[[\"args\",[\"hello\"]]]}}],
   \"points\":{\"end\":{\"after_step\":0,\"components\":[\"stdout\",\"exit_code\"]}}}
  {\"steps\":[{\"action\":\"request\",\"input\":{\"$map\":[[\"method\",\"GET\"],
   [\"path\",\"/items/1\"]]}}],
   \"points\":{\"read\":{\"after_step\":0,\"components\":[\"result\"]}}}
  {\"steps\":[{\"action\":\"call\",\"input\":{\"$map\":[[\"fn\",\"inc\"],[\"args\",[2]]]}}],
   \"points\":{\"end\":{\"after_step\":0,\"components\":[\"result\"]}}}
$map is a map as a list of [key, value] pairs. Write each body on a single line;
ata inputs --json shows the recorded ones.

With --record, ATA captures inputs automatically and deduplicates them by
scenario id before recording (or writing to --out FILE, or `-` for stdout,
without modifying migration state):
  HTTP mode (http-sequence migrations or --upstream URL): starts a local
    loopback reverse proxy (--port PORT, ephemeral by default) and sets
    ATA_RECORD_URL for `-- <cmd...>`. Without `-- <cmd...>`, proxies until
    Enter or EOF on stdin. Use --sequence to combine all requests from the
    run into one multi-step scenario.
  CLI mode (generated --old/--new migrations): exposes a shim in ATA_RECORD_CMD
    (and on PATH when the old command is a single executable) for `-- <cmd...>`,
    capturing args, stdin and added/modified env vars.

With --as generator, FILE is a command that prints input lines (args lines or
scenario bodies for --old/--new migrations; scenario bodies for --manifest
migrations). It receives the maximum number of inputs wanted as its last
argument and in ATA_COUNT, plus ATA_SEED (0 in ata diff; a secret OS CSPRNG
seed in ata --final). It must print no more than that. ata diff runs it in a
copy of the project folder; ata --final runs it in its own secret batch with
its content digest bound in evidence. To stop running one, give the same
command with --remove; ata lists the saved ones:
  ata add \"python3 more.py\" --as generator --remove

--json prints part, as, notes and next, for inputs added, known and repeated,
and removed for a generator that was removed.
Exit codes: 0 done, 2 nothing was changed.";

pub(crate) const INPUTS_HELP: &str = "\
Examples:
  ata inputs
  ata inputs main --json

Prints each recorded input with its full id, which ata remove-inputs takes, and
with any marks (fixed/vary) that ata add and ata start were given. One run of a program
is printed as an args line, anything else as a scenario body. ata add takes these
lines again, but in a migration set up with --manifest it takes only
scenario bodies, not args lines. A long line is cut and says how many characters
it has; ata add does not take it then, so use --json, which holds it whole.

Inputs that the policy hides, and secret ones that no final check has used, are
never listed. When the hidden ones are not chosen yet, nothing is listed, and
the answer says so: the first final check chooses them.

--json prints units, each with unit, withheld and inputs. An input has
scenario_id, and input or, for anything but one run of a program, body.
Exit codes: 0 done, 2 error.";

pub(crate) const SNAPSHOT_HELP: &str = "\
A migration runs from a pinned copy of its manifest and of the files that the
manifest names. After you change one of them, this command pins the new version.
Earlier final checks then no longer count, and every report says how often the
copy was replaced.

It needs an interactive terminal, because only a person may do this. To change
the commands or options of a migration set up with --old and --new, use
ata start --again instead.";

pub(crate) const RECOVER_HELP: &str = "\
Needed after the project was moved or cloned, or when its log was changed. The
command shows what the pinned copy of the manifest runs and where it differs from
the files that are there now, because the log that names this copy is not trusted.

Type recover to start the new history and to pin the copy again. If it is not
yours, type recover-only: then nothing of it runs, and you pin the files that are
there now with ata snapshot. It needs an interactive terminal, because only a
person may do this.";

pub(crate) const DISCOVER_HELP: &str = "\
Manifest usage:
  \"discover\": {\"mode\": \"default\", \"command\": [\"ata\", \"operation\", \"discover\"]}
Reads the request on stdin and replies on stdout, as a host command with the
manifest directory as working directory. The units are the keys of the
manifest's `scenario_pools`. Needs no drivers and accepts every target; use
`own` or `refine` to refuse one.";

pub(crate) const PREPARE_HELP: &str = "\
Manifest usage:
  \"prepare\": {\"mode\": \"default\", \"command\": [\"ata\", \"operation\", \"prepare\"],
    \"slots\": {\"build\": [\"go\", \"build\", \"-o\", \"bin/target\", \".\"],
              \"artifacts\": {\"target\": \"bin/target\"}, \"target_artifact\": \"target\"}}
Slots, all optional (others are refused except `x-` extensions):
  build            argument vector run in the target workspace before binding;
                   a bare executable name found on PATH; nonzero exit refuses
                   the operation with `build_failed`
  env              string map of extra environment variables for `build`
  artifacts        binding name -> target-workspace-relative path (file, folder,
                   or \".\" for the whole workspace); list what the target driver
                   runs so evidence binds it
  target_artifact  the key in `artifacts` of the built executable or library
                   (must designate a file, not a folder)
Reads the request (with the unit) on stdin and replies on stdout.";

pub(crate) const DRIVER_COMMAND_HELP: &str = "\
Manifest usage: \"command\": [\"ata\", \"driver\", \"command\"], \"execution\" is
\"batch\" or \"sequence\". Slots:
  program          required; argument vector prefix. Strings pass verbatim (a
                   first string is a bare name looked up on PATH);
                   {\"file\": \"<key>\"} or {\"artifact\": \"<key>\"} names a
                   file in `bindings.files` or a prepared artifact in
                   `bindings.artifacts`; a first element may also be
                   {\"run_file\": \"<path>\"} for a file in the run directory
                   (later elements use a plain relative path)
  run_files        optional map of run-directory paths to bindings
                   ({\"original_file\"}, {\"shared_file\"}, {\"artifact\"}, or
                   {\"file\"}) copied there before each scenario (folders leave
                   out `.git`, `.ata`, and `ignored_names`; paths must not
                   overlap)
  pass_env         optional distinct variable names forwarded from the driver's
                   environment (refuses `ATA_AUTHORITY_DIR`, `XDG_DATA_HOME`,
                   and names also set in `env`; only names enter evidence)
  env              variables set for every step (starts empty, then `pass_env`,
                   then `env`, then step `env`; nothing else is inherited)
  output_files     paths in the run directory that `files` reports
  timeout_seconds  per-step limit, 10 by default
  memory_mb        resident memory limit per process tree in MiB (default 1024;
                   0 disables the limit)
Step: {\"action\": \"run\", \"input\": {\"$map\": [[\"args\", [\"-v\"]],
  [\"stdin\", {\"$bytes\": \"...\"}], [\"env\", {\"$map\": [[\"K\", \"v\"]]}]]}}
`stdin` and `env` are optional. Steps of a scenario share a working directory
holding copies of `run_files` (or empty when omitted); the driver makes the copy
once and puts back everything a scenario changed before the next scenario runs.
When `run_files` is set, the run directory's absolute path (including its
resolved form) is replaced with `/run-directory` in `stdout`, `stderr`,
`files`, and `changed_files`. Observations: `stdout`, `stderr` ($bytes),
`exit_code` (int), `files` (output path -> $bytes) and `changed_files`: every
path that differs from the start of the scenario -> $bytes, null when it is gone,
{\"$map\": [[\"link\", text]]} or {\"$map\": [[\"folder\", true]]} for an empty
folder; without `.git`, `.ata`, and `ignored_names`, and at most 4 MiB in all.
Each scenario of a batch, or each step of a sequence, must finish within 30
seconds.";

pub(crate) const DRIVER_HTTP_SEQUENCE_HELP: &str = "\
Manifest usage: \"command\": [\"ata\", \"driver\", \"http-sequence\"], \"execution\"
is \"sequence\". Slots:
  app              required; the service entry file: a relative path under
                   `root`, {\"file\": \"<key>\"}, {\"artifact\": \"<key>\"} or, with
                   `run_files`, {\"run_file\": \"<path>\"} for a file in the run
                   directory; the service prints its loopback port as its first
                   LF-terminated stdout line
  launch           optional argument vector placed before `app` (or with
                   \"{app}\" placeholder); strings or binding references
  run_files        optional map of run-directory paths to bindings, as for
                   `ata driver command`; may be {}
  output_files     paths in the run directory that `files` reports; needs
                   `run_files`
  headers          lowercase response header names to observe (default [])
  timeout_seconds  per-port and per-request deadline in (0, 600] (default 10)
  memory_mb        resident memory limit per process tree in MiB (default 1024;
                   0 disables the limit)
  observations     declared components: `result`, and with `run_files` also
                   `files` and `changed_files`
Step: {\"action\": \"request\", \"input\": {\"$map\": [[\"method\", \"GET\"],
  [\"path\", \"/items/{id}\"], [\"headers\", {\"$map\": []}],
  [\"body\", ...], [\"bind\", {\"$map\": [[\"id\", [\"id\"]]]}]]}}
Without `run_files` the service runs in the folder of `app`. With it, the service
runs in a run directory of copies, which is put back between scenarios, and the
directory's path is shown as `/run-directory` in the response body, observed
headers, `files` and `changed_files`.
Observations: `result` ({ok: {$map: [[status, int], [headers, $map],
[body, value]]}}), `files` (output path -> content) and `changed_files` (as for
`ata driver command`). A file that is JSON with an object or array at the top is
a value, so a contract rule can select inside it; other files are $bytes. At
most 4 MiB for each output file, and for all changed files together. Files are
captured after the response, while the service still runs: a later write is not
seen.";

pub(crate) const DECIDE_HELP: &str = "\
No proposal stops the work: the user can decide them all at the end.
`ata decide` shows each waiting one with its review; approve, reject or leave it.

Decision modes, set per project:
  ask    every proposal waits for you (default)
  auto   contract proposals take effect without you
  skip   every proposal takes effect without you, removed inputs, gate policies
         and new recordings too

Every report says what was accepted without you. `skip` is weaker than the
others: recorded results and the gate policy can change without you. All of this
needs an interactive terminal, but a process of the same user can imitate one,
so ATA cannot tell it from you; each change of mode is listed in the reports.";

#[derive(Parser)]
#[command(
    name = "ata",
    version,
    about = "Migrate code with verified behavior",
    help_template = ATA_HELP_TEMPLATE,
    after_long_help = ATA_HELP
)]
pub(crate) struct Args {
    /// Project root.
    #[arg(long, global = true, default_value = ".")]
    pub(crate) project: PathBuf,
    /// Local authority directory outside `.ata/` (overrides `ATA_AUTHORITY_DIR`).
    #[arg(long, global = true, help_heading = "Advanced")]
    pub(crate) authority: Option<PathBuf>,
    /// Emit the result as canonical JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// Run the final behavior check and print the report.
    #[arg(long = "final", num_args = 0.., value_name = "UNIT")]
    pub(crate) final_units: Option<Vec<String>>,
    /// Force a new run even when nothing changed.
    #[arg(long, requires = "final_units")]
    pub(crate) again: bool,
    /// Strict verification mode (larger secret batches, optional checkers, technical details).
    #[arg(long, requires = "final_units")]
    pub(crate) strict: bool,
    /// Show technical details (digests, rule ids, raw values).
    #[arg(long, requires = "final_units")]
    pub(crate) verbose: bool,
    /// Gate execution environment (`local` or `separate`).
    #[arg(long, value_enum, requires = "final_units", help_heading = "Advanced")]
    pub(crate) env: Option<GateEnvArg>,
    /// Show the hidden inputs and results of the last final check. Runs nothing. Only for a person
    /// in a terminal, and not with --json.
    #[arg(long, num_args = 0..=1, value_name = "UNIT", conflicts_with = "final_units")]
    pub(crate) show_hidden: Option<Option<String>>,
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

impl Args {
    /// Like `try_parse_from`, but the units of `--final` and `--show-hidden` may also stand apart
    /// from the flag, as in `ata --final --strict main`. Only with one of these flags is a loose
    /// word a unit: without them it stays an unknown subcommand, so a mistyped command runs nothing.
    pub(crate) fn try_parse_any_order<I>(argv: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        const APART: &str = "units_apart";
        let argv: Vec<OsString> = argv.into_iter().map(Into::into).collect();
        let flagged = argv
            .iter()
            .take_while(|arg| *arg != "--")
            .filter_map(|arg| arg.to_str())
            .any(|arg| {
                matches!(
                    arg.split_once('=').map_or(arg, |(flag, _)| flag),
                    "--final" | "--show-hidden"
                )
            });
        let mut command = Self::command();
        if flagged {
            command = command.arg(
                Arg::new(APART)
                    .num_args(0..)
                    .action(ArgAction::Append)
                    .hide(true),
            );
        }
        let mut matches = command.try_get_matches_from_mut(argv)?;
        let apart: Vec<String> = match flagged {
            true => matches.remove_many(APART).into_iter().flatten().collect(),
            false => Vec::new(),
        };
        let mut args =
            Self::from_arg_matches_mut(&mut matches).map_err(|err| err.format(&mut command))?;
        if apart.is_empty() {
            return Ok(args);
        }
        if let Some(units) = &mut args.final_units {
            units.extend(apart);
        } else if let Some(unit @ None) = &mut args.show_hidden
            && apart.len() == 1
        {
            *unit = apart.into_iter().next();
        } else {
            return Err(command.error(
                clap::error::ErrorKind::TooManyValues,
                "--show-hidden takes at most one unit",
            ));
        }
        Ok(args)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum GateEnvArg {
    Local,
    Separate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ModeArg {
    Ask,
    Auto,
    Skip,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Connect an old and a new program, record what the old one does, and show how to go on.
    #[command(after_long_help = START_HELP)]
    Start(Box<crate::commands::start::Start>),
    /// List the recorded inputs with their ids. Never lists hidden or unused secret inputs.
    #[command(after_long_help = INPUTS_HELP)]
    Inputs {
        /// Without it, the inputs of every unit are listed.
        unit: Option<String>,
    },
    /// Replace the session's pinned tool snapshot from the current manifest and bound files.
    #[command(after_long_help = SNAPSHOT_HELP)]
    Snapshot,
    /// Record more inputs, or save a program that prints inputs for `ata diff`.
    #[command(after_long_help = ADD_HELP)]
    Add(crate::commands::add::Add),
    /// Propose to remove recorded inputs from a unit. They count until the proposal is approved.
    RemoveInputs {
        unit: String,
        #[arg(required = true, value_name = "SCENARIO_ID")]
        scenario_ids: Vec<String>,
        /// Explanation the user will review.
        #[arg(long, value_name = "TEXT")]
        reason: String,
    },
    /// Run two programs on the same inputs and show where they differ: those of the migration in
    /// this folder, or any two without setup.
    #[command(after_long_help = DIFF_HELP)]
    Diff(crate::commands::diff::Diff),
    /// Propose a migration contract (set-contract), gate policy (set-policy), or stderr ignore rule for user review.
    #[command(group(ArgGroup::new("document").required(true).args(["contract", "policy", "ignore_stderr"])))]
    Propose {
        unit: String,
        /// Contract document file.
        #[arg(long)]
        contract: Option<PathBuf>,
        /// Gate policy document file.
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Propose a contract rule that ignores stderr for this unit.
        #[arg(long)]
        ignore_stderr: bool,
        /// Explanation the user will review.
        #[arg(long)]
        reason: String,
    },
    /// Interactively decide proposals, or set who decides them.
    #[command(after_long_help = DECIDE_HELP)]
    #[command(group(ArgGroup::new("decision").args(["approve", "reject"])))]
    Decide {
        /// Without it, all waiting proposals are shown one after another.
        #[arg(requires = "decision")]
        proposal: Option<String>,
        #[arg(long, requires = "proposal")]
        approve: bool,
        #[arg(long, requires = "proposal")]
        reject: bool,
        /// Set which proposals take effect without you.
        #[arg(long, value_enum, conflicts_with_all = ["proposal", "approve", "reject"])]
        mode: Option<ModeArg>,
    },
    /// Interactively authorize a new trusted history suffix after authority was lost.
    #[command(after_long_help = RECOVER_HELP)]
    Recover,
    /// Reproduce baselines on the original side and sign the reproduction events.
    Reproduce { units: Vec<String> },
    /// Run a default tool operation (host command; reads the request on stdin).
    #[command(subcommand, hide = true)]
    Operation(crate::commands::operation::Operation),
    /// Run a shipped driver for a tool manifest (`["ata", "driver", <name>]`) on stdin/stdout.
    #[command(hide = true)]
    Driver {
        #[command(subcommand)]
        name: crate::commands::driver::Name,
    },
    /// Run a shipped fuzzer (`["ata", "fuzzer", <name>]`) on stdin/stdout.
    #[command(hide = true)]
    Fuzzer {
        #[command(subcommand)]
        name: crate::commands::fuzzer::Name,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        Args::try_parse_from(["ata"].iter().chain(args))
            .map(|args| args.command.expect("expected subcommand"))
    }

    #[test]
    fn final_flags_and_ignore_stderr_parse_cleanly() {
        let bare = Args::try_parse_from(["ata", "--final"]).unwrap();
        assert_eq!(bare.final_units.as_deref(), Some(&[][..]));
        assert!(bare.command.is_none());
        assert!(!bare.again);
        assert!(!bare.strict);
        assert!(!bare.verbose);
        assert_eq!(bare.env, None);

        let full = Args::try_parse_from([
            "ata",
            "--final",
            "calc",
            "--again",
            "--strict",
            "--verbose",
            "--env",
            "separate",
            "--json",
        ])
        .unwrap();
        assert_eq!(full.final_units.as_deref(), Some(&["calc".to_owned()][..]));
        assert!(full.again);
        assert!(full.strict);
        assert!(full.verbose);
        assert!(full.json);
        assert_eq!(full.env, Some(GateEnvArg::Separate));

        let json_first = Args::try_parse_from(["ata", "--json", "--final", "calc"]).unwrap();
        assert!(json_first.json);
        assert_eq!(
            json_first.final_units.as_deref(),
            Some(&["calc".to_owned()][..])
        );

        let global_before_subcommand =
            Args::try_parse_from(["ata", "--json", "start", "--old", "old", "--new", "new"])
                .unwrap();
        assert!(global_before_subcommand.json);
        assert!(global_before_subcommand.final_units.is_none());
        assert!(matches!(
            global_before_subcommand.command,
            Some(Command::Start(_))
        ));

        assert!(Args::try_parse_from(["ata", "init"]).is_err());
        assert!(Args::try_parse_from(["ata", "init", "--help"]).is_err());

        let Command::Propose {
            unit,
            contract,
            policy,
            ignore_stderr,
            reason,
        } = parse(&[
            "propose",
            "calc",
            "--ignore-stderr",
            "--reason",
            "tracebacks differ",
        ])
        .unwrap()
        else {
            panic!("expected propose");
        };
        assert_eq!(unit, "calc");
        assert!(contract.is_none());
        assert!(policy.is_none());
        assert!(ignore_stderr);
        assert_eq!(reason, "tracebacks differ");

        assert!(matches!(
            parse(&["start", "--old", "old", "--new", "new"]).unwrap(),
            Command::Start(_)
        ));
        assert!(matches!(
            parse(&["diff", "old", "new"]).unwrap(),
            Command::Diff(_)
        ));
    }

    #[test]
    fn status_inputs_and_hidden_view_parse() {
        let bare = Args::try_parse_from(["ata"]).unwrap();
        assert!(bare.command.is_none() && bare.final_units.is_none());
        assert_eq!(bare.show_hidden, None);

        let hidden = |args: &[&str]| {
            let args = Args::try_parse_from(["ata", "--show-hidden"].iter().chain(args));
            args.map(|args| args.show_hidden)
        };
        assert_eq!(hidden(&[]).unwrap(), Some(None));
        assert_eq!(hidden(&["calc"]).unwrap(), Some(Some("calc".into())));
        assert!(hidden(&["calc", "other"]).is_err());
        assert!(hidden(&["--final"]).is_err());

        for (args, expected) in [(&["inputs"][..], None), (&["inputs", "calc"], Some("calc"))] {
            let Command::Inputs { unit } = parse(args).unwrap() else {
                panic!("expected inputs");
            };
            assert_eq!(unit.as_deref(), expected);
        }
        assert!(parse(&["add", "gen", "--as", "generator", "--remove"]).is_ok());
    }

    #[test]
    fn units_may_stand_apart_from_final_and_show_hidden() {
        let parse = |args: &[&str]| Args::try_parse_any_order(["ata"].iter().chain(args));
        for order in [
            &["--final", "--strict", "main"][..],
            &["--strict", "--final", "main"],
            &["main", "--strict", "--final"],
            &["--final", "--env", "separate", "main", "--strict"],
            &["--final=main", "--strict"],
        ] {
            let args = parse(order).unwrap();
            assert_eq!(args.final_units.unwrap(), ["main"], "{order:?}");
            assert!(args.strict && args.command.is_none(), "{order:?}");
        }
        let both = parse(&["--final", "a", "--strict", "b"]).unwrap();
        assert_eq!(both.final_units.unwrap(), ["a", "b"]);
        for order in [
            &["--show-hidden", "--project", "p", "main"][..],
            &["main", "--show-hidden"],
        ] {
            let args = parse(order).unwrap();
            assert_eq!(args.show_hidden, Some(Some("main".into())), "{order:?}");
        }
        for wrong in [
            &["statsu"][..],
            &["--strict", "main"],
            &["--json", "statsu"],
            &["--show-hidden", "a", "b"],
            &["--show-hidden", "--json", "a", "b"],
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn input_commands_require_their_source_ids_and_reason() {
        assert!(matches!(
            parse(&["add", "-", "--part", "calc"]).unwrap(),
            Command::Add(_)
        ));

        let Command::RemoveInputs {
            unit,
            scenario_ids,
            reason,
        } = parse(&["remove-inputs", "calc", "a", "b", "--reason", "wrong"]).unwrap()
        else {
            panic!("expected remove-inputs");
        };
        assert_eq!((unit.as_str(), reason.as_str()), ("calc", "wrong"));
        assert_eq!(scenario_ids, ["a", "b"]);

        for incomplete in [
            &["add"][..],
            &["add", "file.jsonl", "--record"],
            &["add", "file.jsonl", "--out", "out.jsonl"],
            &["add", "--out", "out.jsonl"],
            &["add", "--sequence"],
            &["add", "--record", "--remove"],
            &["remove-inputs", "calc", "--reason", "wrong"],
            &["remove-inputs", "calc", "a"],
        ] {
            assert!(parse(incomplete).is_err(), "{incomplete:?}");
        }

        assert!(matches!(
            parse(&["add", "--record"]).unwrap(),
            Command::Add(_)
        ));
        let Command::Add(rec) = parse(&[
            "add",
            "--record",
            "--part",
            "api",
            "--out",
            "cap.jsonl",
            "--sequence",
            "--upstream",
            "http://127.0.0.1:3000",
            "--port",
            "8080",
            "--",
            "pytest",
            "-q",
        ])
        .unwrap() else {
            panic!("expected add --record");
        };
        assert!(rec.record);
        assert!(rec.sequence);
        assert_eq!(rec.part.as_deref(), Some("api"));
        assert_eq!(rec.upstream.as_deref(), Some("http://127.0.0.1:3000"));
        assert_eq!(rec.port, Some(8080));
        assert_eq!(rec.command, ["pytest", "-q"]);
    }

    #[test]
    fn memory_mb_parses_for_start_and_diff() {
        let max = ata_host::MAX_MEMORY_MB.to_string();
        let over_max = (ata_host::MAX_MEMORY_MB + 1).to_string();
        for value in ["0", "4096", max.as_str()] {
            assert!(matches!(
                parse(&[
                    "start",
                    "--old",
                    "old",
                    "--new",
                    "new",
                    "--memory-mb",
                    value
                ])
                .unwrap(),
                Command::Start(_)
            ));
            assert!(matches!(
                parse(&["diff", "--memory-mb", value]).unwrap(),
                Command::Diff(_)
            ));
        }
        assert!(parse(&["start", "--memory-mb", "512"]).is_err());
        assert!(Args::try_parse_any_order(["ata", "--final", "--memory-mb", "512"]).is_err());
        for bad in ["-1", over_max.as_str()] {
            assert!(
                parse(&["start", "--old", "old", "--new", "new", "--memory-mb", bad]).is_err(),
                "{bad}"
            );
            assert!(parse(&["diff", "--memory-mb", bad]).is_err(), "{bad}");
        }
    }
}
