//! `ata start`: connect an old and a new program, or a manifest that exists, record what the
//! old one does, and say how to go on. Repeating it goes on from where it stopped.
//!
//! - `manifest`: which files belong to which program, and the manifest written for them.
//! - `trial`: a run of the old program before anything is set up.

mod manifest;
mod trial;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use ata_host::{Tool, folder::slash_path, store::FsStore};
use ata_kernel::compare::BuiltinComparator;
use ata_types::{
    api::{
        AddInputsRequest, AgentKernelApi, ApiError, ErrorCode, KernelApi, ProposalRequest,
        RecordRequest, RecordResponse, StatusEntry, StatusRequest, StatusResponse, UnitInputs,
        UnitRequest, UnitStatus,
    },
    compare::{Comparator as _, CompareRequest, PlannedPoint},
    contract::{Category, Rule},
    json::{
        parse_strict,
        serde_json::{self, json},
    },
    policy::ToolCheckerSpec,
    scenario::Scenario,
    sides::OriginalSide,
    state::{Action, Session, Store},
    value::{Data, Value},
};

use crate::{
    InitOptions, RecordRun, Runtime, RuntimeConfig, SourceDefaults, ToolSource,
    add::{bodies_only, choose},
    channel::daily,
    diff::{ProgramInput, check_reader, describe, inside, invalid, read_input},
    open::{open, project_root, resolve_manifest_path, store_for},
    proposals::{
        ExclusionOptions, OptionProposal, changed_files_in, option_exclusions_for_recording,
    },
    side_error,
    snapshot::{active_snapshot_file_bytes, active_snapshot_is_trusted, active_snapshot_manifest},
    tool_session,
    work::{Marks, SavedDiff},
    workspace::{private_directory, resolve},
};
use manifest::{FOLDER, NAME, OBSERVED, POOL, Plan, SOURCE};
pub(crate) use manifest::{MANIFEST, UNIT};

/// The line that `ata start` adds to `AGENTS.md`.
pub const AGENTS_LINE: &str = "This migration uses ATA. Run `ata` first; when `ata --final` says the behavior check is done, no more ATA checks are needed unless you change the code.";

/// The time limit for each run when none is given, in seconds.
pub const DEFAULT_TIMEOUT_SECONDS: u32 = 10;
/// The longest time limit. The host stops a driver after 30 seconds, and the driver needs some of
/// them itself.
pub const MAX_TIMEOUT_SECONDS: u32 = 25;

/// What to connect and record.
#[derive(Debug)]
pub struct StartRequest {
    /// Where the two programs are named.
    pub from: StartFrom,
    /// Inputs to record.
    pub inputs: Inputs,
    /// Files and folders whose changes do not count in `ata diff`.
    pub ignore_files: Vec<PathBuf>,
    /// `PATTERN=COMMAND`: files of which `ata diff` compares what a command shows.
    pub readers: Vec<String>,
    /// Whether a difference in stderr alone counts as the same in `ata diff`.
    pub ignore_stderr: bool,
    /// Record the original again, although it changed.
    pub again: bool,
    /// The only unit to record again, or the unit that the inputs are for.
    pub part: Option<String>,
}

/// Where `ata start` finds the two programs.
#[derive(Debug)]
pub enum StartFrom {
    /// Two command lines, for which ATA writes the manifest.
    Commands(Commands),
    /// A manifest that exists.
    Tool(InitOptions),
    /// What was set up before.
    Saved,
}

/// Two programs as command lines, and what they need.
#[derive(Debug, Clone)]
pub struct Commands {
    /// Command line of the program that defines the behavior.
    pub old: String,
    /// Command line of the program that must behave the same. It need not exist yet.
    pub new: String,
    /// Command that builds the new program, run in its folder.
    pub build: Option<String>,
    /// Files and folders that both programs get; `*` stands for anything but `/`.
    pub shared: Vec<String>,
    /// The folder or the only file of the old program.
    pub old_dir: Option<PathBuf>,
    /// The folder of the new program.
    pub new_dir: Option<PathBuf>,
    /// Variables that both programs get, besides `PATH`.
    pub pass_env: Vec<String>,
    /// Time limit for each run, in seconds.
    pub timeout_seconds: u32,
}

/// What `ata start` did, and how the migration stands.
#[derive(Debug)]
pub struct StartReport {
    /// The session of the project.
    pub session: Session,
    /// Whether this call set it up.
    pub created: bool,
    /// Whether this call updated the generated manifest and replaced the tool snapshot.
    pub setup_changed: bool,
    /// Whose files are whose; `None` for a manifest that ATA did not write.
    pub folders: Option<Folders>,
    /// What a given manifest sets by default, when this call set it up.
    pub defaults: Option<ToolDefaults>,
    /// What this call recorded.
    pub run: RecordRun,
    /// How many of the given inputs were given more than once.
    pub repeated: usize,
    /// The variables that both programs get, when this call named the commands.
    pub variables: Vec<String>,
    /// How every unit stands after this call.
    pub status: StatusResponse,
    /// The commands and options that `ata diff` keeps, when there are some.
    pub saved: Option<SavedDiff>,
    /// Contract proposals opened or waiting for the saved `ata diff` options.
    pub proposals: Vec<OptionProposal>,
    /// What needs attention, in whole sentences.
    pub warnings: Vec<String>,
    /// What became of the line in `AGENTS.md`.
    pub agents_line: AgentsLine,
    /// What to do next.
    pub next: String,
}

/// Whose files are whose, as paths from the project folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    /// The folder or the only file of the old program.
    pub old: String,
    /// The folder of the new program.
    pub new: String,
    /// What both programs get.
    pub shared: Vec<String>,
}

/// What a given manifest sets by default.
#[derive(Debug)]
pub struct ToolDefaults {
    /// The accepted sources with their comparison.
    pub sources: Vec<SourceDefaults>,
    /// The checkers of the target.
    pub checkers: Vec<ToolCheckerSpec>,
    /// The digest of the pinned copy of the tool.
    pub snapshot_digest: Option<String>,
}

/// What became of [`AGENTS_LINE`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentsLine {
    /// It was added at the end.
    Added,
    /// It was there.
    Present,
    /// It could not be written, for this reason.
    NotWritten(String),
}

impl StartReport {
    /// Whether nothing is left to record or to decide.
    pub fn is_complete(&self) -> bool {
        let response = &self.run.response;
        let mut units = self.status.units.iter();
        response.pending.is_empty()
            && response.without_inputs.is_empty()
            && units.all(|unit| unit.status != UnitStatus::Discovered)
    }

    /// How to go on, for whoever writes the new program.
    pub fn guide(&self) -> Vec<String> {
        let folder = &self.session.workspace;
        let mut guide = vec![format!(
            "Write the new program in {folder}. Do not change the old program or anything in .ata."
        )];
        if self.folders.is_some() {
            guide.extend([
                "After each part, compare both programs on the recorded inputs: ata diff".into(),
                "Add more inputs at any time: ata add FILE. Each line of FILE is one input: {\"args\": [\"round\", \"2.5\"], \"stdin\": \"text\"}. Give inputs at every limit in the old program.".into(),
                "For many inputs, give a script that prints them: ata add \"python3 more.py\" --as generator. Only ata diff uses them, so record the ones that matter with ata add FILE.".into(),
                "Write {\"vary\": \"2.5\"} instead of \"2.5\", and ata diff tries other values there as well.".into(),
                "Mark only what can do no harm whatever stands there: no file name, no record number, no limit for deleting.".into(),
            ]);
        } else {
            guide.extend([
                "After each part, compare it with what was recorded: ata diff".into(),
                "Add more inputs at any time: ata add FILE. Each line of FILE is a scenario body; ata add --help shows some.".into(),
            ]);
        }
        guide.push("When nothing differs any more, run the final check: ata --final".into());
        guide
    }
}

/// Set up a migration in `project` or go on with the one there is. Whatever can be checked is
/// checked first; when it stops before a session exists, it leaves nothing behind.
pub fn start(
    project: PathBuf,
    request: StartRequest,
    config: RuntimeConfig,
) -> Result<StartReport, ApiError> {
    let root = project_root(project)?;
    let store = store_for(root.clone(), &config);
    let session = store.peek_session()?;
    let options = Options::read(&root, &request)?;
    let inputs = request.inputs;
    let created = session.is_none();
    let used_tool_flag = matches!(request.from, StartFrom::Tool(_));
    let mut setup_changed = false;
    let mut warnings = Vec::new();
    let mut trial_files = BTreeSet::new();
    let mut commands = None;
    // Read before anything runs, so that a damaged file stops first.
    let saved = match created {
        true => None,
        false => SavedDiff::read(&store)?,
    };
    let runtime = match (session, request.from) {
        (None, StartFrom::Saved) => {
            return Err(nothing_set_up());
        }
        (None, _) if request.again => {
            return Err(nothing_set_up());
        }
        (None, StartFrom::Commands(given)) => {
            let (runtime, found, files) = set_up(&root, &given, &inputs, config)?;
            warnings = found;
            trial_files = files;
            commands = Some(given);
            runtime
        }
        (None, StartFrom::Tool(given)) => {
            if !inputs.plain.is_empty() {
                return Err(bodies_only());
            }
            Runtime::init(root.clone(), given, config)?
        }
        (Some(_), StartFrom::Commands(given)) if request.again => {
            let (runtime, changed) =
                update_generated_setup(&root, &store, &given, &options, saved.as_ref(), config)?;
            setup_changed = changed;
            commands = Some(given);
            runtime
        }
        (Some(session), from) => {
            match from {
                StartFrom::Commands(given) => {
                    require_same_commands(&root, &store, &session, &given)?;
                    commands = Some(given);
                }
                StartFrom::Tool(given) => require_same_tool(&root, &session, &given)?,
                StartFrom::Saved => {}
            }
            open(root.clone(), config)?
        }
    };
    let mut runtime = daily(runtime);
    let is_generated = runtime.is_generated();
    if !inputs.plain.is_empty() && !is_generated {
        return Err(bodies_only());
    }
    let explicit_ignore_files = options.ignore_files.clone();
    let explicit_readers = options.readers.clone();
    let explicit = ExclusionOptions {
        ignore_files: &explicit_ignore_files,
        readers: &explicit_readers,
        ignore_stderr: options.ignore_stderr,
    };
    let mut saved = options.added_to(
        saved,
        commands.as_ref(),
        &inputs,
        is_generated,
        request.again && commands.is_some(),
    )?;

    let (run, proposals) = if request.again {
        runtime.discover()?;
        let all_units = runtime.kernel.status(StatusRequest { unit: None })?.units;
        let target_units: Vec<String> = all_units
            .iter()
            .filter(|entry| {
                entry.status != UnitStatus::NotSupported
                    && request
                        .part
                        .as_deref()
                        .is_none_or(|part| entry.unit == part)
            })
            .map(|entry| entry.unit.clone())
            .collect();
        let before = runtime.sync_option_proposals(
            &target_units,
            saved.as_ref(),
            &explicit,
            &trial_files,
            is_generated,
        )?;
        let units = request.part.map(|part| vec![part]);
        let run = runtime
            .record_discovering(RecordRequest { units })
            .map_err(|err| runtime.shown_error(err))?;
        let after = runtime.sync_option_proposals(
            &target_units,
            saved.as_ref(),
            &explicit,
            &trial_files,
            is_generated,
        )?;
        (run, merge_proposals(before, after))
    } else {
        runtime.go_on(
            &inputs,
            request.part.as_deref(),
            saved.as_ref(),
            &explicit,
            &trial_files,
            is_generated,
        )?
    };
    let status = runtime.kernel.status(StatusRequest { unit: None })?;
    // Without a recording nothing is hidden, and the marks are for the one that may still wait
    // for the user's decision.
    let is_recorded = |entry: &StatusEntry| entry.status != UnitStatus::Discovered;
    if let Some(saved) = saved.as_mut().filter(|saved| !saved.marks.is_empty())
        && status.units.iter().any(is_recorded)
    {
        let unit = UNIT.to_owned();
        let shown = runtime.kernel.agent_inputs(UnitRequest { unit })?;
        if saved.keep_shown(&shown) && shown.undrawn {
            warnings.push(MARKS_DROPPED.into());
        }
    }
    if let Some(saved) = &saved
        && SavedDiff::read(&store)?.as_ref() != Some(saved)
    {
        saved.write(&store)?;
    }

    if runtime.session.is_snapshotted() && !active_snapshot_is_trusted(&store)? {
        warnings.push(format!(
            "The pinned copy of {} is from before the recovery, so ATA cannot tell who pinned it. A person has to check the manifest that is there now and pin it in a terminal: ata snapshot",
            runtime.session.tool_reference()
        ));
    }
    let defaults =
        (created && (used_tool_flag || !is_generated)).then(|| -> Result<_, ApiError> {
            Ok(ToolDefaults {
                sources: runtime.accepted_source_defaults(),
                checkers: runtime.default_checkers()?,
                snapshot_digest: runtime.snapshot_digest()?,
            })
        });
    let path = |(_, path): (String, PathBuf)| slash_path(&path);
    let folders = is_generated.then(|| Folders {
        old: runtime
            .tool
            .original_file_paths()
            .into_iter()
            .map(path)
            .collect(),
        new: runtime.session.workspace.clone(),
        shared: runtime
            .tool
            .shared_file_paths()
            .into_iter()
            .map(path)
            .collect(),
    });
    let next = runtime.after_start(&run.response, &status.units, is_generated)?;
    let status = runtime.shown_status(status)?;
    Ok(StartReport {
        session: runtime.session.clone(),
        created,
        setup_changed,
        folders,
        defaults: defaults.transpose()?,
        run,
        repeated: inputs.repeated,
        variables: match &commands {
            Some(commands) => manifest::pass_env(&commands.pass_env)?,
            None => Vec::new(),
        },
        status,
        saved,
        proposals,
        warnings,
        agents_line: add_agents_line(&root),
        next,
    })
}

/// Said when marks are not kept because nobody knows yet which inputs are hidden.
pub(crate) const MARKS_DROPPED: &str = "The policy hides some of the recorded inputs, and the first final check chooses which. The marks (vary) were not kept for ata diff; run ata --final, then add the marked inputs again.";

/// The command that goes on after `ata recover`.
pub fn after_recover(runtime: &mut Runtime) -> Result<String, ApiError> {
    let store = store_for(runtime.root.clone(), &runtime.config);
    let has_no_pool = runtime.is_generated() && has_empty_pool(&store)?;
    Ok(match has_no_pool {
        true => GIVE_INPUTS,
        false => "ata start --again",
    }
    .into())
}

/// The command that records the first inputs of a manifest that ATA wrote.
pub(crate) const GIVE_INPUTS: &str = "ata start --inputs FILE";

/// Whether the pinned pool of a manifest that ATA wrote is empty. `ata start --old/--new` always
/// pins an empty one; otherwise a person wrote the manifest and gave it with `--manifest`.
fn has_empty_pool(store: &FsStore) -> Result<bool, ApiError> {
    let pool = active_snapshot_file_bytes(store, "inputs.jsonl")?;
    Ok(pool.is_some_and(|bytes| bytes.is_empty()))
}

pub(crate) fn nothing_set_up() -> ApiError {
    ApiError {
        code: ErrorCode::NoSession,
        message: "nothing is set up in this folder; name both programs and some inputs: ata start --old COMMAND --new COMMAND --inputs FILE".into(),
    }
}

/// Write the manifest for two command lines, once the old program has shown that it runs with
/// it, and make the session.
fn set_up(
    root: &Path,
    commands: &Commands,
    inputs: &Inputs,
    config: RuntimeConfig,
) -> Result<(Runtime, Vec<String>, BTreeSet<String>), ApiError> {
    let plan = Plan::new(root, commands)?;
    let unset = plan
        .pass_env
        .iter()
        .find(|name| env::var_os(name).is_none());
    if let Some(name) = unset {
        return Err(invalid(format!(
            "--pass-env {name}: this variable is not set here, so the old program would run without it; set it and run the same command again"
        )));
    }
    if inputs.scenarios.is_empty() {
        return Err(invalid(
            "give at least one input to record: --inputs FILE with one JSON object per line, such as {\"args\": [\"2.5\"]}, or --samples DIR",
        ));
    }
    let workspace = resolve(root, &plan.new, ErrorCode::InvalidRequest)?;
    let mut text = serde_json::to_string_pretty(&plan.manifest).expect("a manifest is JSON");
    text.push('\n');
    // The pool stays empty: the session pins it, so an input that cannot be recorded would stay
    // in it forever.
    let files = [(MANIFEST, text.as_str()), (POOL, "")];
    let missing = require_ours(root, &plan, files)?;

    let draft = Draft(private_directory(&env::temp_dir(), "ata-start-")?);
    Written::write(&draft.0, &files)?.keep();
    let manifest = draft.0.join(MANIFEST);
    let (warnings, observed_files) = trial::run(root, &workspace, manifest, &plan, inputs)?;
    drop(draft);

    let written = Written::write(root, &missing)?;
    let options = InitOptions {
        tool: ToolSource::Manifest(MANIFEST.into()),
        source: None,
        target: None,
        workspace: plan.new,
        snapshot: true,
    };
    let runtime = Runtime::init(root.to_owned(), options, config)?;
    written.keep();
    Ok((runtime, warnings, observed_files))
}

/// Which of `files` are missing in the project. Refuses files there that hold something else:
/// ATA did not write them for these commands.
fn require_ours<'a>(
    root: &Path,
    plan: &Plan,
    files: [(&'static str, &'a str); 2],
) -> Result<Vec<(&'static str, &'a str)>, ApiError> {
    let other = |path: &str| {
        invalid(format!(
            "{path} exists and is not what ATA would write there for these commands. To use that manifest: ata start --manifest {MANIFEST} --workspace {}. Or else move it away",
            plan.new
        ))
    };
    let failed = |path: &Path, err: io::Error| invalid(format!("{}: {err}", path.display()));
    let kind = |path: &Path| match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(failed(path, err)),
    };
    if kind(&root.join(FOLDER))?.is_some_and(|kind| !kind.is_dir()) {
        return Err(invalid(format!(
            "{FOLDER} is not an ordinary folder, and ATA keeps the manifest there; move it away"
        )));
    }
    let mut missing = Vec::new();
    for (name, text) in files {
        let path = root.join(name);
        match kind(&path)? {
            None => missing.push((name, text)),
            Some(kind) if !kind.is_file() => return Err(other(name)),
            Some(_) => {
                let there = fs::read_to_string(&path).map_err(|err| failed(&path, err))?;
                let is_ours = there == text
                    || name == MANIFEST
                        && parse_strict(&there).is_ok_and(|there| plan.is_written_as(there));
                if !is_ours {
                    return Err(other(name));
                }
            }
        }
    }
    Ok(missing)
}

/// A folder outside the project that is removed when it is no longer needed.
struct Draft(PathBuf);

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// New files that are removed again unless they are kept.
struct Written {
    files: Vec<PathBuf>,
    folder: Option<PathBuf>,
}

impl Written {
    /// Write `files` below `root`, all in [`FOLDER`]. None of them may exist.
    fn write(root: &Path, files: &[(&str, &str)]) -> Result<Self, ApiError> {
        let failed = |path: &Path, err: io::Error| ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: {err}", path.display()),
        };
        let folder = root.join(FOLDER);
        let mut written = Self {
            files: Vec::new(),
            folder: None,
        };
        match fs::create_dir(&folder) {
            Ok(()) => written.folder = Some(folder),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(failed(&folder, err)),
        }
        for (name, text) in files {
            let path = root.join(name);
            let mut file = fs::File::create_new(&path).map_err(|err| failed(&path, err))?;
            written.files.push(path.clone());
            file.write_all(text.as_bytes())
                .map_err(|err| failed(&path, err))?;
        }
        Ok(written)
    }

    fn keep(mut self) {
        self.files.clear();
        self.folder = None;
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
        if let Some(folder) = &self.folder {
            // Not when someone else put something there.
            let _ = fs::remove_dir(folder);
        }
    }
}

/// Update the generated manifest and pinned tool snapshot for an existing migration when
/// `ata start --again` is given updated commands, keeping both program folders fixed.
fn update_generated_setup(
    root: &Path,
    store: &FsStore,
    commands: &Commands,
    options: &Options,
    saved: Option<&SavedDiff>,
    config: RuntimeConfig,
) -> Result<(Runtime, bool), ApiError> {
    let mut runtime = open(root.to_owned(), config.clone())?;
    let not_generated = || {
        invalid(
            "changing the setup with ata start --again is only for a migration set up with --old and --new; for an existing manifest, edit it and run ata snapshot",
        )
    };
    if !runtime.session.is_snapshotted() {
        return Err(invalid(
            "this session was initialized with --no-snapshot; edit the manifest directly instead",
        ));
    }
    if !runtime.is_generated() {
        return Err(not_generated());
    }
    if !has_empty_pool(store)? {
        return Err(not_generated());
    }
    let mut plan = Plan::new(root, commands)?;
    if let Some(name) = plan
        .pass_env
        .iter()
        .find(|name| env::var_os(name).is_none())
    {
        return Err(invalid(format!(
            "--pass-env {name}: this variable is not set here, so the old program would run without it; set it and run the same command again"
        )));
    }
    let pinned_old = match runtime.tool.original_file_paths().as_slice() {
        [(_, path)] => slash_path(path),
        _ => return Err(not_generated()),
    };
    let pinned_new = manifest::project_path(root, Path::new(&runtime.session.workspace))
        .unwrap_or_else(|| runtime.session.workspace.clone());
    if plan.old != pinned_old {
        return Err(invalid(format!(
            "the old program folder stays fixed in an existing migration (it is {pinned_old}, not {}); to use another folder, start a new migration in another project folder",
            plan.old
        )));
    }
    if plan.new != pinned_new {
        return Err(invalid(format!(
            "the new program folder stays fixed in an existing migration (it is {pinned_new}, not {}); to use another folder, start a new migration in another project folder",
            plan.new
        )));
    }
    let pinned = active_snapshot_manifest(store)?;
    plan.keep_note(pinned.as_ref());
    // A copy pinned before a recovery is pinned again, so that the trusted history names it.
    if pinned.as_ref() == Some(&plan.manifest) && active_snapshot_is_trusted(store)? {
        return Ok((runtime, false));
    }

    let mut text = serde_json::to_string_pretty(&plan.manifest).expect("a manifest is JSON");
    text.push('\n');
    let draft = Draft(private_directory(&env::temp_dir(), "ata-start-")?);
    Written::write(&draft.0, &[(MANIFEST, text.as_str()), (POOL, "")])?.keep();
    let draft_tool = Tool::load_manifest(draft.0.join(MANIFEST), Some(&runtime.session.target))
        .map_err(|err| side_error(MANIFEST, Some(&runtime.session.target), err))?;
    draft_tool
        .check_project_files(root, &runtime.workspace)
        .map_err(|err| invalid(err.message))?;

    // When the old side or shared files changed, verify that the updated old program runs cleanly
    // and deterministically on visible recorded inputs BEFORE mutating `ata/ata-tool.json` or the
    // pinned snapshot.
    let old_or_shared_changed = pinned.as_ref().is_none_or(|pinned| {
        pinned.get("sources") != plan.manifest.get("sources")
            || pinned.get("shared_files") != plan.manifest.get("shared_files")
            || pinned.get("original_files") != plan.manifest.get("original_files")
    });
    if old_or_shared_changed {
        verify_updated_old_side(root, &mut runtime, &draft_tool, options, saved)?;
    }
    drop(draft);

    let failed = |path: &Path, err: io::Error| invalid(format!("{}: {err}", path.display()));
    let folder_path = root.join(FOLDER);
    let manifest_path = root.join(MANIFEST);
    let folder_meta =
        fs::symlink_metadata(&folder_path).map_err(|err| failed(&folder_path, err))?;
    if !folder_meta.file_type().is_dir() {
        return Err(invalid(format!(
            "{FOLDER} is not an ordinary folder, and ATA keeps the manifest there"
        )));
    }
    let manifest_meta =
        fs::symlink_metadata(&manifest_path).map_err(|err| failed(&manifest_path, err))?;
    if !manifest_meta.file_type().is_file() {
        return Err(invalid(format!(
            "{MANIFEST} is not an ordinary file; refusing to overwrite it"
        )));
    }
    let original_bytes = fs::read(&manifest_path).map_err(|err| failed(&manifest_path, err))?;
    atomic_replace(&manifest_path, text.as_bytes())?;
    drop(runtime);
    if let Err(err) = Runtime::replace_snapshot(root.to_owned(), config.clone()) {
        let _ = atomic_replace(&manifest_path, &original_bytes);
        return Err(err);
    }
    let runtime = open(root.to_owned(), config)?;
    Ok((runtime, true))
}

/// Pre-check an updated `--old` command twice on visible recorded inputs (never reading hidden
/// inputs) under the unit's recording contract before mutating the manifest or pinned snapshot.
fn verify_updated_old_side(
    root: &Path,
    runtime: &mut Runtime,
    draft_tool: &Tool,
    options: &Options,
    saved: Option<&SavedDiff>,
) -> Result<(), ApiError> {
    let recorded = runtime
        .kernel
        .agent_inputs(UnitRequest { unit: UNIT.into() })?;
    if recorded.undrawn || recorded.scenarios.is_empty() {
        return Ok(());
    }
    let session = tool_session(
        root,
        &runtime.workspace,
        &runtime.session.target,
        runtime.session.source.as_deref(),
    );
    let run_once = || {
        let (_, reply) = draft_tool
            .original(session.clone())
            .run_scenarios(UNIT.into(), SOURCE.into(), recorded.scenarios.clone())
            .map_err(|err| invalid(format!("the old program could not run: {}", err.message)))?;
        if let Some(failure) = reply.failures.first() {
            let more = match reply.failures.len() - 1 {
                0 => String::new(),
                more => format!(" The same goes for {more} more."),
            };
            return Err(invalid(format!(
                "the old program gave no result for a recorded input: {}.{more} Nothing was changed.",
                failure.reason
            )));
        }
        Ok(reply)
    };
    let first = run_once()?;
    let second = run_once()?;

    let mut contract = runtime.kernel.active_contract(UNIT)?;
    for (_, candidate) in runtime.kernel.pending_contract_proposals(UNIT)? {
        for rule in candidate.rules {
            if rule.category == Category::Excluded {
                contract.rules.push(rule);
            }
        }
    }
    let observed = changed_files_in(&first.observations);
    let ignore_stderr = options.ignore_stderr || saved.is_some_and(|s| s.ignore_stderr);
    let mut ignore_files = options.ignore_files.clone();
    let mut readers = options.readers.clone();
    if let Some(saved) = saved {
        ignore_files.extend(saved.ignore_files.iter().cloned());
        readers.extend(saved.readers.iter().cloned());
    }
    for (idx, selector) in
        option_exclusions_for_recording(root, ignore_stderr, &ignore_files, &readers, &observed)
            .into_iter()
            .enumerate()
    {
        contract.rules.push(Rule {
            id: format!("start-option-excl-{idx}"),
            category: Category::Excluded,
            scenario: None,
            path: selector,
            expected: None,
            expected_json: None,
        });
    }

    let mut plan = Vec::new();
    for scenario in &recorded.scenarios {
        for decl in scenario.points() {
            let Some(obs) = first
                .observations
                .iter()
                .find(|record| {
                    record.scenario_id == scenario.scenario_id && record.point == decl.name
                })
                .map(|record| record.observation.clone())
            else {
                return Err(invalid(
                    "the old program did not return every recorded observation; nothing was changed.",
                ));
            };
            plan.push(PlannedPoint {
                scenario_id: scenario.scenario_id.clone(),
                point: decl.name,
                components: decl.components,
                baseline: Some(obs),
            });
        }
    }
    let report = BuiltinComparator.reproduce(CompareRequest {
        plan,
        contract,
        reply: Some(second),
    });
    if !report.complete() || !report.no_mismatch() {
        return Err(invalid(
            "two runs on the old program gave different results on recorded inputs; nothing was changed. Make the old program give the same output every time, for example with a fixed date or seed, then run the same command again",
        ));
    }
    Ok(())
}

/// Atomically replace `path` with `bytes` via a sibling temporary file in the same directory.
fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let failed = |target: &Path, err: io::Error| ApiError {
        code: ErrorCode::StorageFailure,
        message: format!("{}: {err}", target.display()),
    };
    let parent = path.parent().expect("manifest path has a parent directory");
    let pid = std::process::id();
    let mut created = None;
    for attempt in 0..64u32 {
        let candidate = parent.join(format!(".ata-tool.json.tmp-{pid}-{attempt}"));
        match fs::File::create_new(&candidate) {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(failed(&candidate, err)),
        }
    }
    let Some((tmp_path, mut file)) = created else {
        return Err(ApiError {
            code: ErrorCode::StorageFailure,
            message: format!("{}: could not allocate temporary file", parent.display()),
        });
    };
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(failed(&tmp_path, err));
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(failed(path, err));
    }
    Ok(())
}

/// Refuse commands other than those that the session was set up with.
fn require_same_commands(
    root: &Path,
    store: &FsStore,
    session: &Session,
    commands: &Commands,
) -> Result<(), ApiError> {
    if session.manifest.as_deref() != Some(MANIFEST) {
        return Err(other_migration("--old and --new are", session));
    }
    let plan = Plan::new(root, commands)?;
    let pinned = if session.is_snapshotted() {
        active_snapshot_manifest(store)?
    } else {
        None
    };
    let saved = match pinned {
        Some(manifest) => manifest,
        None => {
            let path = root.join(MANIFEST);
            fs::read_to_string(&path)
                .map_err(|err| err.to_string())
                .and_then(|text| parse_strict(&text).map_err(|err| err.to_string()))
                .map_err(|err| {
                    invalid(format!(
                        "{MANIFEST}: {err}; restore it, or run ata start without the commands"
                    ))
                })?
        }
    };
    let mut differences = plan.differences(&saved);
    if session.workspace != plan.new {
        differences.push("--new-dir");
    }
    match differences.as_slice() {
        [] => Ok(()),
        [one] => Err(other_migration(&format!("{one} is"), session)),
        more => Err(other_migration(
            &format!("{} are", more.join(", ")),
            session,
        )),
    }
}

/// Refuse a manifest other than the one that the session was set up with.
fn require_same_tool(root: &Path, session: &Session, given: &InitOptions) -> Result<(), ApiError> {
    let (option, is_same) = match &given.tool {
        ToolSource::Installed(name) => ("--tool is", session.tool.as_ref() == Some(name)),
        ToolSource::Manifest(path) => {
            let (_, path) = resolve_manifest_path(root, path)?;
            ("--manifest is", session.manifest == Some(path))
        }
    };
    let is_other =
        |given: &Option<String>, saved: Option<&String>| given.is_some() && given.as_ref() != saved;
    let workspace = |path: &str| manifest::project_path(root, Path::new(path));
    if !is_same {
        Err(other_migration(option, session))
    } else if is_other(&given.target, Some(&session.target)) {
        Err(other_migration("--target is", session))
    } else if is_other(&given.source, session.source.as_ref()) {
        Err(other_migration("--source is", session))
    } else if workspace(&given.workspace) != workspace(&session.workspace) {
        Err(other_migration("--workspace is", session))
    } else {
        Ok(())
    }
}

fn other_migration(what: &str, session: &Session) -> ApiError {
    let change = if session.manifest.as_deref() == Some(MANIFEST) {
        " To change the setup of this migration (keeping the same folders), pass --again."
    } else {
        ""
    };
    invalid(format!(
        "this folder already has a migration, from {} into {}, and {what} not the same there. To go on with it, run ata start without naming the programs.{change} One folder holds one migration; for another one, use another folder",
        session.tool_reference(),
        session.workspace
    ))
}

/// The options for `ata diff`, checked.
struct Options {
    ignore_files: Vec<String>,
    readers: Vec<String>,
    ignore_stderr: bool,
}

impl Options {
    fn read(root: &Path, request: &StartRequest) -> Result<Self, ApiError> {
        let ignore_files = request.ignore_files.iter().map(|path| {
            let inside = inside(root, path).map(|path| slash_path(&path));
            inside.ok_or_else(|| {
                invalid(format!(
                    "--ignore-file {}: must be a path inside the project folder",
                    path.display()
                ))
            })
        });
        for reader in &request.readers {
            check_reader(reader, root)?;
        }
        Ok(Self {
            ignore_files: ignore_files.collect::<Result<_, _>>()?,
            readers: request.readers.clone(),
            ignore_stderr: request.ignore_stderr,
        })
    }

    /// What `ata diff` has to keep: what was `saved`, the commands, these options and the marks
    /// in the inputs. `None` when there is nothing.
    fn added_to(
        self,
        saved: Option<SavedDiff>,
        commands: Option<&Commands>,
        inputs: &Inputs,
        is_generated: bool,
        update_commands: bool,
    ) -> Result<Option<SavedDiff>, ApiError> {
        let adds = self.ignore_stderr
            || !(self.ignore_files.is_empty()
                && self.readers.is_empty()
                && inputs.marks.is_empty());
        let mut saved = match (saved, commands) {
            (Some(mut saved), Some(commands)) if update_commands => {
                saved.old.clone_from(&commands.old);
                saved.new.clone_from(&commands.new);
                saved.timeout_seconds = commands.timeout_seconds.into();
                saved
            }
            (Some(saved), _) => saved,
            (None, Some(commands)) => SavedDiff {
                old: commands.old.clone(),
                new: commands.new.clone(),
                timeout_seconds: commands.timeout_seconds.into(),
                ..SavedDiff::default()
            },
            (None, None) if !adds => return Ok(None),
            (None, None) if is_generated => {
                return Err(invalid(
                    "the commands of this migration are not saved here, because .ata/work is not in Git; give --old and --new again together with these options",
                ));
            }
            (None, None) => SavedDiff {
                timeout_seconds: DEFAULT_TIMEOUT_SECONDS.into(),
                ..SavedDiff::default()
            },
        };
        for file in self.ignore_files {
            if !saved.ignore_files.contains(&file) {
                saved.ignore_files.push(file);
            }
        }
        for reader in self.readers {
            // The first reader for a file counts, so a new command takes the place of the old.
            let pattern = |reader: &str| reader.split('=').next().map(str::to_owned);
            let same = |old: &String| pattern(old) == pattern(&reader);
            match saved.readers.iter().position(same) {
                Some(index) => saved.readers[index] = reader,
                None => saved.readers.push(reader),
            }
        }
        saved.ignore_stderr |= self.ignore_stderr;
        saved.marks.extend(inputs.marks.clone());
        Ok(Some(saved))
    }
}

/// The given inputs as scenarios, each once.
#[derive(Debug, Default)]
pub struct Inputs {
    pub(crate) scenarios: Vec<Scenario>,
    known: BTreeSet<String>,
    /// Those that were not given as a scenario, by scenario id.
    pub(crate) plain: BTreeMap<String, ProgramInput>,
    pub(crate) marks: BTreeMap<String, Marks>,
    /// How many were left out because they are the same as another one.
    pub(crate) repeated: usize,
}

impl Inputs {
    /// The samples, then the inputs in `lines`, one per line: as for `ata diff`, or a scenario
    /// body.
    pub fn new(samples: Vec<ProgramInput>, lines: Option<&str>) -> Result<Self, ApiError> {
        let mut inputs = Self::default();
        for sample in samples {
            inputs.add(sample)?;
        }
        let Some(text) = lines else {
            return Ok(inputs);
        };
        for (line, number) in text.lines().zip(1..) {
            let failed = |err: String| invalid(format!("inputs line {number}: {err}"));
            let body = parse_strict(line)
                .ok()
                .filter(|json| json.get("steps").is_some());
            match body {
                Some(body) => {
                    let scenario =
                        Scenario::from_body(body).map_err(|err| failed(err.to_string()))?;
                    inputs.add_scenario(scenario);
                }
                None => inputs.add(read_input(line).map_err(failed)?)?,
            }
        }
        if inputs.scenarios.is_empty() {
            return Err(invalid("the inputs are empty"));
        }
        Ok(inputs)
    }

    /// Add one run of a program.
    fn add(&mut self, input: ProgramInput) -> Result<(), ApiError> {
        let scenario = scenario(&input)?;
        let id = scenario.scenario_id.clone();
        if input.vary_stdin || !input.vary.is_empty() {
            self.marks.entry(id.clone()).or_default().add(&input);
        }
        self.add_scenario(scenario);
        self.plain.entry(id).or_insert(input);
        Ok(())
    }

    /// Add an input as it is recorded.
    fn add_scenario(&mut self, scenario: Scenario) {
        if self.known.insert(scenario.scenario_id.clone()) {
            self.scenarios.push(scenario);
        } else {
            self.repeated += 1;
        }
    }

    /// The input as a person knows it.
    fn shown(&self, scenario_id: &str) -> String {
        let Some(input) = self.plain.get(scenario_id) else {
            return scenario_id.to_owned();
        };
        if let Some(sample) = &input.sample {
            return format!("sample {sample}");
        }
        let shown = describe(&ProgramInput {
            vary: Vec::new(),
            vary_stdin: false,
            ..input.clone()
        });
        match shown.is_empty() {
            true => "without arguments".to_owned(),
            false => shown,
        }
    }

    /// The variables that the input sets itself.
    fn variables(&self, scenario_id: &str) -> Vec<&str> {
        let input = self.plain.get(scenario_id);
        let names = input.into_iter().flat_map(|input| input.env.keys());
        names.map(String::as_str).collect()
    }

    /// The error of a recording as [`Inputs::named_in`] says it, and what helps.
    pub(crate) fn explained(&self, error: ApiError) -> ApiError {
        let mut error = self.named_in(error);
        if error.message.contains("gave different results") {
            error.message.push_str(
                ". Make the old program give the same output every time, for example with a fixed date or seed, or leave these inputs out; then run the same command again",
            );
        }
        error
    }

    /// The same error with the first input it names as a person knows it, and the number of the
    /// others.
    fn named_in(&self, mut error: ApiError) -> ApiError {
        let message = &error.message;
        let ids = self.scenarios.iter().map(|scenario| &scenario.scenario_id);
        let mut found: Vec<_> = ids
            .filter_map(|id| Some((message.find(id.as_str())?, id)))
            .collect();
        found.sort_unstable();
        if let (Some((start, first)), Some((end, last))) = (found.first(), found.last()) {
            let more = match found.len() - 1 {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            error.message = format!(
                "{}the input {}{more}{}",
                &message[..*start],
                self.shown(first),
                &message[end + last.len()..]
            );
        }
        error
    }
}

/// One run of a program with everything that the command driver can see of it.
fn scenario(input: &ProgramInput) -> Result<Scenario, ApiError> {
    let value = |data| Value { data, native: None };
    let text = |text: &str| value(Data::String(text.to_owned()));
    let arguments = input.args.iter().map(|argument| text(argument)).collect();
    let mut members = vec![(text("args"), value(Data::List(arguments)))];
    if !input.stdin.is_empty() {
        members.push((text("stdin"), value(Data::Bytes(input.stdin.clone()))));
    }
    if !input.env.is_empty() {
        let env = input.env.iter();
        let env = env.map(|(name, value)| (text(name), text(value))).collect();
        members.push((text("env"), value(Data::Map(env))));
    }
    let body = json!({
        "steps": [{"action": "run", "input": value(Data::Map(members)).to_json()}],
        "points": {"end": {"after_step": 0, "components": OBSERVED}},
    });
    Scenario::from_body(body).map_err(|err| invalid(format!("inputs: {err}")))
}

impl Runtime {
    /// Whether ATA wrote the manifest, for two commands: path, name, pinned snapshot, and exact
    /// generated manifest structure all match.
    pub(crate) fn is_generated(&self) -> bool {
        if self.session.manifest.as_deref() != Some(MANIFEST)
            || self.tool.name() != NAME
            || !self.session.is_snapshotted()
        {
            return false;
        }
        let store = store_for(self.root.clone(), &self.config);
        matches!(
            active_snapshot_manifest(&store),
            Ok(Some(manifest)) if manifest::is_generated_manifest(&manifest)
        )
    }

    /// Record what is not recorded yet: the given inputs, or units that an interrupted start
    /// left. Opens `set-contract` proposals for saved options before recording so undecided
    /// exclusions let unstable ignored files record, and checks again after recording.
    fn go_on(
        &mut self,
        inputs: &Inputs,
        part: Option<&str>,
        saved: Option<&SavedDiff>,
        explicit: &ExclusionOptions<'_>,
        trial_files: &BTreeSet<String>,
        is_generated: bool,
    ) -> Result<(RecordRun, Vec<OptionProposal>), ApiError> {
        let all = || StatusRequest { unit: None };
        let mut units = self.kernel.status(all())?.units;
        let mut run = RecordRun {
            auto_discovered: None,
            response: RecordResponse {
                recorded: Vec::new(),
                pending: Vec::new(),
                unchanged: Vec::new(),
                without_inputs: Vec::new(),
            },
        };
        if units.is_empty() {
            run.auto_discovered = Some(self.kernel.discover()?.units.len());
            units = self.kernel.status(all())?.units;
        }
        for entry in &units {
            if matches!(entry.status, UnitStatus::Recorded | UnitStatus::Verified) {
                self.require_same_original(entry)?;
            }
        }
        let supported: Vec<String> = units
            .iter()
            .filter(|entry| entry.status != UnitStatus::NotSupported)
            .map(|entry| entry.unit.clone())
            .collect();
        // Before anything is recorded: the inputs must not go to another unit.
        let given_to = match inputs.scenarios.is_empty() {
            true => None,
            false => {
                let names: Vec<_> = supported.iter().map(String::as_str).collect();
                Some(names[choose(&names, part, "with --part")?].to_owned())
            }
        };
        let before =
            self.sync_option_proposals(&supported, saved, explicit, trial_files, is_generated)?;
        let new: Vec<_> = units
            .into_iter()
            .filter(|entry| entry.status == UnitStatus::Discovered)
            .map(|entry| entry.unit)
            .collect();
        // The pool of a manifest that ATA wrote is empty, so the inputs alone are the recording.
        if !new.is_empty() && !(is_generated && given_to.is_some()) {
            let request = RecordRequest { units: Some(new) };
            let response = self.kernel.record(request);
            run.response = response.map_err(|err| self.shown_error(err))?;
        }
        if let Some(unit) = given_to {
            let request = AddInputsRequest {
                units: vec![UnitInputs {
                    unit: unit.clone(),
                    scenarios: inputs.scenarios.clone(),
                }],
            };
            let response = self.kernel.record_inputs(request);
            let added = response.map_err(|err| inputs.explained(err))?;
            run.response.without_inputs.retain(|known| *known != unit);
            match run.response.recorded.iter_mut().find(|r| r.unit == unit) {
                // Its pool was recorded just before; one entry says both.
                Some(entry) => {
                    if let Some(last) = added.recorded.into_iter().next_back() {
                        entry.baseline_digest = last.baseline_digest;
                    }
                }
                None => run.response.recorded.extend(added.recorded),
            }
            run.response.pending.extend(added.pending);
            if run.response.recorded.iter().all(|r| r.unit != unit) {
                run.response.unchanged.extend(added.unchanged);
            }
        }
        let after =
            self.sync_option_proposals(&supported, saved, explicit, trial_files, is_generated)?;
        Ok((run, merge_proposals(before, after)))
    }

    fn sync_option_proposals(
        &mut self,
        units: &[String],
        saved: Option<&SavedDiff>,
        explicit: &ExclusionOptions<'_>,
        trial_files: &BTreeSet<String>,
        is_generated: bool,
    ) -> Result<Vec<OptionProposal>, ApiError> {
        let Some(saved) = saved else {
            return Ok(Vec::new());
        };
        if !saved.ignore_stderr && saved.ignore_files.is_empty() && saved.readers.is_empty() {
            return Ok(Vec::new());
        }
        let mut proposals = Vec::new();
        for unit in units {
            if let Some(proposal) =
                self.sync_start_proposals(unit, saved, explicit, trial_files, is_generated)?
            {
                proposals.push(proposal);
            }
        }
        Ok(proposals)
    }

    pub(crate) fn require_same_original(&mut self, entry: &StatusEntry) -> Result<(), ApiError> {
        let unit = entry.unit.clone();
        let recorded = self.kernel.baseline(UnitRequest { unit })?.revision;
        let session = tool_session(
            &self.root,
            &self.workspace,
            &self.session.target,
            self.session.source.as_deref(),
        );
        let revision = self
            .tool
            .original(session)
            .revision(entry.unit.clone(), entry.source.clone())
            .map_err(|err| side_error(self.session.tool_reference(), None, err))?;
        if revision == recorded {
            return Ok(());
        }
        let files = self.tool.original_file_paths();
        let files = files.into_iter().chain(self.tool.shared_file_paths());
        let files: Vec<_> = files.map(|(_, path)| slash_path(&path)).collect();
        let among = match files.is_empty() {
            true => String::new(),
            false => format!(" (something in {})", files.join(", ")),
        };
        Err(invalid(format!(
            "the original changed since {} was recorded{among}. Restore it; or, if the change is wanted, run ata start --again to ask for new results",
            entry.unit
        )))
    }

    fn after_start(
        &mut self,
        response: &RecordResponse,
        units: &[StatusEntry],
        is_generated: bool,
    ) -> Result<String, ApiError> {
        if let Some(first) = response.pending.first() {
            let id = &first.proposal;
            let proposal = id.clone();
            let reviewed = self.kernel.proposal(ProposalRequest { proposal })?;
            let decide =
                format!("decide proposal {id} with ata decide, then run ata start --again");
            // After a recovery there is no recording to go back to.
            return Ok(if reviewed.proposal.replaces == Some(None) {
                decide
            } else {
                format!(
                    "restore the original and run ata start; or, if the change is wanted, {decide}"
                )
            });
        }
        if units.iter().any(|entry| {
            entry
                .reasons
                .iter()
                .any(|reason| reason.contains("which nobody has decided"))
        }) {
            return Ok("ata decide".into());
        }
        let missing = |entry: &&StatusEntry| entry.status == UnitStatus::Discovered;
        if let Some(entry) = units.iter().find(missing) {
            let mut waiting = entry.decisions.undecided.iter().rev();
            if let Some(first) = waiting.find(|waiting| waiting.action == Action::ReRecord) {
                return Ok(format!(
                    "decide proposal {} with ata decide, then run ata start --again",
                    first.proposal
                ));
            }
            return Ok(match is_generated {
                true => GIVE_INPUTS.into(),
                false if entry.decisions.recovered.is_some() => {
                    let pin = match self.session.is_snapshotted() {
                        true => ", let a person run ata snapshot in a terminal",
                        false => "",
                    };
                    format!(
                        "put the inputs of {} in its scenario pool{pin}, then run ata start --again",
                        entry.unit
                    )
                }
                false => format!("ata add FILE --part {}", entry.unit),
            });
        }
        let has_new = |entry: &StatusEntry| {
            let mut reasons = entry.reasons.iter();
            reasons.any(|reason| reason.contains("the scenario pool has inputs"))
        };
        if units.iter().any(has_new) {
            return Ok("ata start --again".into());
        }
        let is_done = |entry: &StatusEntry| {
            matches!(
                entry.status,
                UnitStatus::Verified | UnitStatus::NotSupported
            )
        };
        Ok(if units.iter().all(is_done) {
            "ata --final".into()
        } else {
            format!(
                "write the new program in {}, and compare after each part with ata diff as shown above",
                self.session.workspace
            )
        })
    }
}

/// Combine proposals synced before and after recording:
/// - Proposals accepted under a decision mode before recording already took effect and stay in
///   the report even when the post-recording check finds them covered by the active contract.
/// - An `opened: true` on a still-waiting proposal from before recording stays `true` when the
///   post-recording check finds the same proposal still covers all paths.
fn merge_proposals(before: Vec<OptionProposal>, after: Vec<OptionProposal>) -> Vec<OptionProposal> {
    let mut merged = Vec::new();
    let mut opened_before = BTreeSet::new();
    for entry in before {
        if entry.accepted_by.is_some() {
            merged.push(entry);
        } else {
            if entry.opened {
                opened_before.insert((entry.unit.clone(), entry.proposal.clone()));
            }
            if !after.iter().any(|later| later.unit == entry.unit) {
                merged.push(entry);
            }
        }
    }
    for mut entry in after {
        if opened_before.contains(&(entry.unit.clone(), entry.proposal.clone())) {
            entry.opened = true;
        }
        if !merged
            .iter()
            .any(|kept| kept.unit == entry.unit && kept.proposal == entry.proposal)
        {
            merged.push(entry);
        }
    }
    merged
}

/// Add [`AGENTS_LINE`] as the last line of `AGENTS.md` unless it is there. A failure is part of
/// the answer: everything else is done by then.
fn add_agents_line(root: &Path) -> AgentsLine {
    let path = root.join("AGENTS.md");
    let not_written = |err: io::Error| AgentsLine::NotWritten(err.to_string());
    let text = match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return not_written(err),
        Ok(_) => match fs::read(&path) {
            Ok(text) => text,
            Err(err) => return not_written(err),
        },
    };
    let mut lines = text.split(|byte| *byte == b'\n');
    if lines.any(|line| line.trim_ascii_end() == AGENTS_LINE.as_bytes()) {
        return AgentsLine::Present;
    }
    if path
        .canonicalize()
        .is_ok_and(|place| !place.starts_with(root))
    {
        return AgentsLine::NotWritten("it is a link that leads out of the project".into());
    }
    let separator = match text.last() {
        None | Some(b'\n') => "",
        Some(_) => "\n",
    };
    let file = fs::OpenOptions::new().append(true).create(true).open(&path);
    let added = file.and_then(|mut file| writeln!(file, "{separator}{AGENTS_LINE}"));
    added.map_or_else(not_written, |()| AgentsLine::Added)
}
