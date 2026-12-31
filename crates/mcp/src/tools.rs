//! MCP tool catalog: the seven daily commands as tools, their arguments and project resolution.
//! Each tool calls the runtime function of its `ata` command and answers like its `--json`.

use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
    time::Duration,
};

use ata_runtime::{
    InitOptions, Runtime, RuntimeConfig, ToolSource,
    add::{AddRequest, Added},
    diff::{SessionDiffRequest, Verdict, read_samples},
    final_report::EndState,
    response,
    start::{
        Commands, DEFAULT_MEMORY_MB, DEFAULT_TIMEOUT_SECONDS, Inputs, MAX_MEMORY_MB,
        MAX_TIMEOUT_SECONDS, StartFrom, StartRequest,
    },
    tool_log::{self, LoggedCommand, Outcome},
};
use ata_types::{
    api::{
        AgentKernelApi as _, ApiError, ErrorCode, GateEnvironment, ProposeContractRequest,
        ProposeRemovalRequest, StatusRequest, UnitStatus,
    },
    json::canonical_json,
    policy::VerificationMode,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json, json};

use crate::{ProjectMode, RpcError};

#[derive(Clone, Copy)]
enum Tool {
    Status,
    Start,
    Diff,
    Add,
    Final,
    Inputs,
    Propose,
}

impl Tool {
    const ALL: [Self; 7] = [
        Self::Status,
        Self::Start,
        Self::Diff,
        Self::Add,
        Self::Final,
        Self::Inputs,
        Self::Propose,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Status => "ata_status",
            Self::Start => "ata_start",
            Self::Diff => "ata_diff",
            Self::Add => "ata_add",
            Self::Final => "ata_final",
            Self::Inputs => "ata_inputs",
            Self::Propose => "ata_propose",
        }
    }

    fn describe(self, dynamic_project: bool) -> Json {
        let string = || json!({"type":"string"});
        let text = |description: &str| json!({"type":"string", "description":description});
        let flag = |description: &str| json!({"type":"boolean", "description":description});
        let strings = |description: &str| json!({"type":"array", "items":{"type":"string"}, "description":description});
        let inputs = || {
            json!({
                "type":"array",
                "items":{"type":"object"},
                "description":"One object per input, such as {\"args\":[\"round\",\"2.5\"],\"stdin\":\"text\"} or with per-input files {\"args\":[\"eval\",\"rules.txt\"],\"files\":{\"rules.txt\":\"...\"}}, or a scenario body with `steps` and `points`. Values auto-vary by default; optional {\"fixed\":...} locks a value and {\"vary\":...} opts a fixed-looking value in. A migration set up with a manifest takes only scenario bodies.",
            })
        };
        let (description, properties, required): (_, _, &[&str]) = match self {
            Self::Status => (
                "Call this first. Says how the migration stands and what to do next. Runs no program.",
                json!({}),
                &[],
            ),
            Self::Start => (
                "Set up a migration and record what the old program does, or go on with the one there is. To set up, name `old`, `new` and `inputs` or `samples`, or a manifest with its `workspace`.",
                json!({
                    "old":text("Command of the program that defines the behavior."),
                    "new":text("Command of the program that must behave the same. It need not exist yet."),
                    "build":text("Command that builds the new program, run in its folder."),
                    "shared":strings("Files or folders that both programs read."),
                    "old_dir":text("Folder, or only file, of the old program, when its command does not show it."),
                    "new_dir":text("Folder of the new program, when its command does not show it."),
                    "pass_env":strings("Variables that both programs get besides PATH."),
                    "timeout_seconds":{"type":"integer", "minimum":1, "maximum":MAX_TIMEOUT_SECONDS},
                    "memory_mb":{"type":"integer", "minimum":0, "maximum":MAX_MEMORY_MB, "description":"Resident memory limit per process tree in MiB (default 1024; 0 disables the limit)."},
                    "inputs":inputs(),
                    "samples":text("Folder whose files are given on stdin, one input each."),
                    "ignore_file":strings("Files or folders whose changes `ata_diff` does not count."),
                    "read_with":strings("FILE=COMMAND: `ata_diff` compares what the command shows of the file."),
                    "ignore_stderr":flag("`ata_diff` does not count differences in stderr."),
                    "again":flag("Record the old program again after it changed, or update the setup of a migration set up from two commands."),
                    "part":text("The part that the inputs are for, or with `again` the only one to record again."),
                    "manifest":text("Manifest path in the project or shared manifest name."),
                    "workspace":text("With a manifest: folder of the new program."),
                    "target":text("With a manifest: one of its targets."),
                    "source":text("With a manifest: use only this source."),
                }),
                &[],
            ),
            Self::Diff => (
                "Compare the new program with the old one on the recorded inputs that may be shown. Run it after each part. It is not the final check.",
                json!({
                    "part":text("Part of the migration, when it has several."),
                    "extra":{"type":"integer", "minimum":0, "description":"How many inputs to make from inputs with variable values (auto-varied by default, with optional fixed/vary marks)."},
                    "timeout_seconds":{"type":"integer", "minimum":1},
                    "memory_mb":{"type":"integer", "minimum":0, "maximum":MAX_MEMORY_MB, "description":"Resident memory limit per process tree in MiB (default 1024; 0 disables the limit)."},
                }),
                &[],
            ),
            Self::Add => (
                "Record more inputs, or save a program that prints inputs for `ata_diff`. Give either `inputs` or `generator`.",
                json!({
                    "inputs":inputs(),
                    "generator":text("Command of a program that prints one input per line."),
                    "remove":flag("With `generator`: stop running this saved command."),
                    "part":text("Part of the migration, when it has several."),
                }),
                &[],
            ),
            Self::Final => (
                "Run the final behavior check and record its outcome. Call it when `ata_diff` shows no difference.",
                json!({
                    "units":strings("Parts to check; all if omitted."),
                    "again":flag("Force a new run although nothing changed. Refused under decision mode ask."),
                }),
                &[],
            ),
            Self::Inputs => (
                "List the recorded inputs that may be shown, with their ids.",
                json!({"unit":string()}),
                &[],
            ),
            Self::Propose => (
                "Propose what cannot be the same: a contract, or the removal of recorded inputs. Give either `contract` or `remove`. Only the person decides; never wait, keep working.",
                json!({
                    "unit":string(),
                    "contract":text("The contract document as JSON text."),
                    "remove":{"type":"array", "minItems":1, "items":{"type":"string"}, "description":"Ids of recorded inputs, from `ata_inputs`."},
                    "reason":text("Why, for the person to read."),
                }),
                &["unit", "reason"],
            ),
        };
        let schema = object(properties, required, dynamic_project);
        json!({"name":self.name(), "description":description, "inputSchema":schema})
    }

    fn request(self, mut args: Arguments) -> Result<Request, ApiError> {
        let request = match self {
            Self::Status => Request::Status,
            Self::Start => Request::Start(Box::new(args.start()?)),
            Self::Diff => Request::Diff(SessionDiffRequest {
                part: args.optional("part")?,
                extra: args.optional("extra")?,
                timeout: args
                    .optional::<NonZeroU32>("timeout_seconds")?
                    .map(|seconds| Duration::from_secs(seconds.get().into())),
                memory_mb: args.optional_memory_mb()?,
                ..SessionDiffRequest::default()
            }),
            Self::Add => Request::Add(args.add()?),
            Self::Final => Request::Final {
                units: args.optional("units")?.unwrap_or_default(),
                again: args.flag("again")?,
            },
            Self::Inputs => Request::Inputs(args.optional("unit")?),
            Self::Propose => {
                let unit = args.required("unit")?;
                let reason = args.required("reason")?;
                match (args.optional("contract")?, args.optional("remove")?) {
                    (Some(contract), None) => Request::ProposeContract(ProposeContractRequest {
                        unit,
                        contract,
                        reason,
                    }),
                    (None, Some(scenario_ids)) => Request::ProposeRemoval(ProposeRemovalRequest {
                        unit,
                        scenario_ids,
                        reason,
                    }),
                    _ => return Err(invalid("give either `contract` or `remove`")),
                }
            }
        };
        if let Some(name) = args.0.keys().next() {
            return Err(invalid(format!("unknown argument {name:?}")));
        }
        Ok(request)
    }
}

fn object(mut properties: Json, required: &[&str], dynamic_project: bool) -> Json {
    if dynamic_project && let Some(map) = properties.as_object_mut() {
        map.insert(
            "project".into(),
            json!({
                "type": "string",
                "description": "Path to the project folder; defaults to the server's working directory.",
            }),
        );
    }
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

// Deliberately nothing that decides, recovers, sets a mode, proposes a policy, replaces the tool
// snapshot or shows hidden inputs: only the person does that, in a terminal.
enum Request {
    Status,
    Start(Box<Start>),
    Diff(SessionDiffRequest),
    Add(AddRequest),
    Final { units: Vec<String>, again: bool },
    Inputs(Option<String>),
    ProposeContract(ProposeContractRequest),
    ProposeRemoval(ProposeRemovalRequest),
}

/// Source of `ata_start` before resolving `manifest` against the project root.
enum StartSource {
    Commands(Commands),
    Manifest {
        manifest: String,
        source: Option<String>,
        target: Option<String>,
        workspace: String,
    },
    Saved,
}

/// The arguments of `ata_start`; paths are still as given.
struct Start {
    from: StartSource,
    inputs: Option<String>,
    samples: Option<PathBuf>,
    ignore_files: Vec<PathBuf>,
    readers: Vec<String>,
    ignore_stderr: bool,
    again: bool,
    part: Option<String>,
}

impl Start {
    fn request(self, project: &Path) -> Result<StartRequest, ApiError> {
        let from = match self.from {
            StartSource::Commands(commands) => StartFrom::Commands(commands),
            StartSource::Manifest {
                manifest,
                source,
                target,
                workspace,
            } => StartFrom::Tool(InitOptions {
                tool: ToolSource::resolve(project, &manifest),
                source,
                target,
                workspace,
                snapshot: true,
            }),
            StartSource::Saved => StartFrom::Saved,
        };
        let directory = self.samples.map(|directory| project.join(directory));
        let samples = match &directory {
            Some(directory) => read_samples(directory)?,
            None => Vec::new(),
        };
        let mut inputs = Inputs::new(samples, self.inputs.as_deref())?;
        inputs.files = directory.into_iter().collect();
        Ok(StartRequest {
            from,
            inputs,
            ignore_files: self.ignore_files,
            readers: self.readers,
            ignore_stderr: self.ignore_stderr,
            again: self.again,
            part: self.part,
        })
    }
}

/// How a command ended, for the tool-use log.
struct Finished {
    answer: Json,
    outcome: Outcome,
    unit: Option<String>,
}

impl Finished {
    /// Name the unit when the command was for exactly one.
    fn of(answer: Json, outcome: Outcome, mut units: Vec<String>) -> Self {
        let last = units.pop();
        Self {
            answer,
            outcome,
            unit: last.filter(|_| units.is_empty()),
        }
    }
}

/// Run a daily command and log how it ended, as `ata` does. A log that cannot be written changes
/// nothing.
fn logged(
    command: LoggedCommand,
    project: &Path,
    config: &RuntimeConfig,
    run: impl FnOnce() -> Result<Finished, ApiError>,
) -> Result<Json, ApiError> {
    let finished = run();
    let (unit, outcome) = match &finished {
        Ok(finished) => (finished.unit.as_deref(), finished.outcome),
        Err(_) => (None, Outcome::Error),
    };
    let _ = tool_log::record(project, config, command, unit, outcome);
    finished.map(|finished| finished.answer)
}

impl Request {
    fn run(self, project: &Path) -> Result<Json, ApiError> {
        let config = RuntimeConfig::from_env();
        Runtime::check_authority(project, &config)?;
        let root = project.to_path_buf();
        match self {
            Self::Status => logged(LoggedCommand::Status, project, &config, || {
                let status = ata_runtime::status::status(root, config.clone())?;
                let answer = ata_runtime::status::to_json(&status);
                Ok(Finished::of(answer, Outcome::Ok, Vec::new()))
            }),
            Self::Start(start) => logged(LoggedCommand::Start, project, &config, || {
                let request = start.request(project)?;
                let report = ata_runtime::start::start(root, request, config.clone())?;
                let answer = response::start(&report);
                let outcome = match report.is_complete() {
                    true => Outcome::Ok,
                    false => Outcome::Incomplete,
                };
                let units = report.status.units.into_iter();
                Ok(Finished::of(
                    answer,
                    outcome,
                    units.map(|entry| entry.unit).collect(),
                ))
            }),
            Self::Diff(request) => logged(LoggedCommand::Diff, project, &config, || {
                let report = ata_runtime::diff::diff_session(root, request, config.clone())?;
                let outcome = match report.verdict() {
                    Verdict::NoDifference => Outcome::Ok,
                    Verdict::Difference => Outcome::Failed,
                    Verdict::NotChecked => Outcome::Incomplete,
                };
                Ok(Finished {
                    answer: response::diff(&report),
                    outcome,
                    unit: report.part,
                })
            }),
            Self::Add(request) => logged(LoggedCommand::Add, project, &config, || {
                let report = ata_runtime::add::add(root, request, config.clone())?;
                let answer = response::add(&report);
                Ok(Finished::of(answer, Outcome::Ok, vec![report.part]))
            }),
            Self::Final { units, again } => logged(LoggedCommand::Final, project, &config, || {
                final_check(root, units, again, config.clone())
            }),
            Self::Inputs(unit) => logged(LoggedCommand::Inputs, project, &config, || {
                let units = ata_runtime::inputs::inputs(root, unit, config.clone())?;
                let answer = ata_runtime::inputs::to_json(&units);
                let units = units.into_iter();
                Ok(Finished::of(
                    answer,
                    Outcome::Ok,
                    units.map(|list| list.unit).collect(),
                ))
            }),
            Self::ProposeContract(request) => ata_runtime::open_agent(root, config)?
                .propose_contract(request)
                .map(|proposed| response::propose(&proposed)),
            Self::ProposeRemoval(request) => ata_runtime::open_agent(root, config)?
                .propose_removal(request)
                .map(|proposed| response::propose(&proposed)),
        }
    }
}

/// `ata --final` without a terminal.
fn final_check(
    project: PathBuf,
    mut units: Vec<String>,
    again: bool,
    config: RuntimeConfig,
) -> Result<Finished, ApiError> {
    let mut runtime = ata_runtime::open_agent(project, config)?;
    if units.is_empty() {
        let states = runtime.agent_status(StatusRequest { unit: None })?;
        units = states
            .into_iter()
            .filter(|state| state.status != UnitStatus::NotSupported)
            .map(|state| state.unit)
            .collect();
        if units.is_empty() {
            return Err(invalid(
                "no supported discovered units; run `ata start` first",
            ));
        }
    }
    let report = runtime.final_check(
        units,
        GateEnvironment::Local,
        VerificationMode::Default,
        again,
    )?;
    let answer = response::final_report(&report);
    let outcome = match report.end_state {
        EndState::Done => Outcome::Ok,
        EndState::Fix => Outcome::Failed,
        EndState::WaitingForDecision => Outcome::Waiting,
    };
    let units = report.units.into_iter();
    Ok(Finished::of(
        answer,
        outcome,
        units.map(|unit| unit.gate.event.unit).collect(),
    ))
}

struct Arguments(Map<String, Json>);

impl Arguments {
    fn required<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, ApiError> {
        self.optional(name)?
            .ok_or_else(|| invalid(format!("missing argument {name:?}")))
    }

    fn optional<T: DeserializeOwned>(&mut self, name: &str) -> Result<Option<T>, ApiError> {
        self.0
            .remove(name)
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| invalid(format!("argument {name:?}: {error}")))
    }

    fn optional_memory_mb(&mut self) -> Result<Option<u64>, ApiError> {
        let memory_mb: Option<u64> = self.optional("memory_mb")?;
        if memory_mb.is_some_and(|mb| mb > MAX_MEMORY_MB) {
            return Err(invalid(format!("`memory_mb` is at most {MAX_MEMORY_MB}")));
        }
        Ok(memory_mb)
    }

    fn flag(&mut self, name: &str) -> Result<bool, ApiError> {
        Ok(self.optional(name)?.unwrap_or(false))
    }

    fn list<T: DeserializeOwned>(&mut self, name: &str) -> Result<Vec<T>, ApiError> {
        Ok(self.optional(name)?.unwrap_or_default())
    }

    /// The inputs as the lines that `ata` reads from a file.
    fn lines(&mut self, name: &str) -> Result<Option<String>, ApiError> {
        let inputs = self.optional::<Vec<Json>>(name)?;
        Ok(inputs.map(|inputs| inputs.iter().map(|input| format!("{input}\n")).collect()))
    }

    fn add(&mut self) -> Result<AddRequest, ApiError> {
        let part = self.optional("part")?;
        let remove = self.flag("remove")?;
        let what = match (self.lines("inputs")?, self.optional("generator")?) {
            (Some(text), None) if !remove => Added::Inputs(text),
            (Some(_), None) => {
                return Err(invalid(
                    "`remove` is for a generator. To take out recorded inputs: ata_propose with `remove`",
                ));
            }
            (None, Some(command)) if remove => Added::RemovedGenerator(command),
            (None, Some(command)) => Added::Generator(command),
            _ => return Err(invalid("give either `inputs` or `generator`")),
        };
        // Inputs come inline here, from no file.
        let files = Vec::new();
        Ok(AddRequest { part, what, files })
    }

    /// The same combinations that the options of `ata start` allow.
    fn start(&mut self) -> Result<Start, ApiError> {
        let old: Option<String> = self.optional("old")?;
        let new: Option<String> = self.optional("new")?;
        let build = self.optional("build")?;
        let shared: Vec<String> = self.list("shared")?;
        let old_dir: Option<PathBuf> = self.optional("old_dir")?;
        let new_dir: Option<PathBuf> = self.optional("new_dir")?;
        let pass_env: Vec<String> = self.list("pass_env")?;
        let timeout = self.optional::<NonZeroU32>("timeout_seconds")?;
        let memory_mb = self.optional_memory_mb()?;
        let inputs = self.lines("inputs")?;
        let samples: Option<PathBuf> = self.optional("samples")?;
        let again = self.flag("again")?;
        let part: Option<String> = self.optional("part")?;
        let manifest: Option<String> = self.optional("manifest")?;
        let workspace: Option<String> = self.optional("workspace")?;
        let target: Option<String> = self.optional("target")?;
        let source: Option<String> = self.optional("source")?;

        let has_command_options = build.is_some()
            || !shared.is_empty()
            || old_dir.is_some()
            || new_dir.is_some()
            || !pass_env.is_empty()
            || timeout.is_some()
            || memory_mb.is_some();
        let has_manifest = manifest.is_some();
        if old.is_some() != new.is_some() || (has_command_options && old.is_none()) {
            return Err(invalid("name both programs: `old` and `new`"));
        }
        if timeout.is_some_and(|seconds| seconds.get() > MAX_TIMEOUT_SECONDS) {
            return Err(invalid(format!(
                "`timeout_seconds` is at most {MAX_TIMEOUT_SECONDS}"
            )));
        }
        if has_manifest && old.is_some() {
            return Err(invalid("give either `old` and `new`, or `manifest`"));
        }
        if has_manifest != workspace.is_some()
            || (!has_manifest && (target.is_some() || source.is_some()))
        {
            return Err(invalid("`manifest` goes with `workspace`"));
        }
        if again && (has_manifest || inputs.is_some() || samples.is_some()) {
            return Err(invalid(
                "`again` takes no `manifest`, `inputs` or `samples`",
            ));
        }
        if part.is_some() && !again && inputs.is_none() && samples.is_none() {
            return Err(invalid("`part` goes with `again`, `inputs` or `samples`"));
        }

        let from = match (old, new, manifest, workspace) {
            (Some(old), Some(new), ..) => StartSource::Commands(Commands {
                old,
                new,
                build,
                shared,
                old_dir,
                new_dir,
                pass_env,
                timeout_seconds: timeout.map_or(DEFAULT_TIMEOUT_SECONDS, NonZeroU32::get),
                memory_mb: memory_mb.unwrap_or(DEFAULT_MEMORY_MB),
            }),
            (.., Some(manifest), Some(workspace)) => StartSource::Manifest {
                manifest,
                source,
                target,
                workspace,
            },
            _ => StartSource::Saved,
        };
        Ok(Start {
            from,
            inputs,
            samples,
            ignore_files: self.list("ignore_file")?,
            readers: self.list("read_with")?,
            ignore_stderr: self.flag("ignore_stderr")?,
            again,
            part,
        })
    }
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

pub(super) fn list(mode: &ProjectMode) -> Json {
    let dynamic_project = matches!(mode, ProjectMode::Dynamic(_));
    json!({"tools":Tool::ALL.map(|tool| tool.describe(dynamic_project))})
}

fn resolve_project(mode: &ProjectMode, args: &mut Arguments) -> Result<PathBuf, ApiError> {
    match mode {
        ProjectMode::Pinned(pinned) => {
            if args.0.remove("project").is_some() {
                return Err(invalid(
                    "project is pinned by --project; cannot select another project",
                ));
            }
            Ok(pinned.clone())
        }
        ProjectMode::Dynamic(default_project) => match args.optional::<String>("project")? {
            None => Ok(default_project.clone()),
            Some(raw) => {
                if raw.trim().is_empty() || raw.contains('\0') {
                    return Err(invalid("argument \"project\" must be a non-empty path"));
                }
                let path = default_project.join(raw);
                // The runtime's error for a missing folder would repeat the path.
                if !path.is_dir() {
                    return Err(ApiError {
                        code: ErrorCode::StorageFailure,
                        message: "the project folder does not exist or cannot be read".into(),
                    });
                }
                Ok(path)
            }
        },
    }
}

pub(super) fn call(mode: &ProjectMode, mut params: Map<String, Json>) -> Result<Json, RpcError> {
    let Some(Json::String(name)) = params.remove("name") else {
        return Err(RpcError::invalid_params("tool name must be a string"));
    };
    let tool = Tool::ALL
        .into_iter()
        .find(|tool| tool.name() == name)
        .ok_or_else(|| RpcError::invalid_params(format!("unknown tool {name:?}")))?;
    let mut args = Arguments(match params.remove("arguments") {
        None => Map::new(),
        Some(Json::Object(args)) => args,
        Some(_) => return Err(RpcError::invalid_params("tool arguments must be an object")),
    });
    let answer = resolve_project(mode, &mut args).and_then(|project| {
        let request = tool.request(args)?;
        request.run(&project)
    });
    let (data, is_error) = match answer {
        Ok(data) => (data, false),
        Err(error) => (response::error(&error), true),
    };
    let text = canonical_json(&data).map_err(|error| RpcError::new(-32603, error))?;
    Ok(json!({"content":[{"type":"text", "text":text}], "isError":is_error}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Json) -> Arguments {
        Arguments(value.as_object().cloned().unwrap())
    }

    #[test]
    fn schemas_expose_memory_mb_with_safe_integer_cap_and_omit_from_final() {
        for tool in [Tool::Start, Tool::Diff] {
            let desc = tool.describe(false);
            let field = &desc["inputSchema"]["properties"]["memory_mb"];
            assert_eq!(field["type"], "integer");
            assert_eq!(field["minimum"], 0);
            assert_eq!(field["maximum"], MAX_MEMORY_MB);
        }
        let final_desc = Tool::Final.describe(false);
        assert!(
            final_desc["inputSchema"]["properties"]
                .get("memory_mb")
                .is_none()
        );
    }

    #[test]
    fn start_and_diff_parse_memory_mb() {
        for (value, expected) in [
            (json!({"old":"a","new":"b"}), DEFAULT_MEMORY_MB),
            (json!({"old":"a","new":"b","memory_mb":0}), 0),
            (json!({"old":"a","new":"b","memory_mb":4096}), 4096),
            (
                json!({"old":"a","new":"b","memory_mb":MAX_MEMORY_MB}),
                MAX_MEMORY_MB,
            ),
        ] {
            let Request::Start(start) = Tool::Start.request(args(value)).unwrap() else {
                panic!("expected Start request");
            };
            let StartSource::Commands(commands) = start.from else {
                panic!("expected Commands");
            };
            assert_eq!(commands.memory_mb, expected);
        }
        assert!(Tool::Start.request(args(json!({"memory_mb":512}))).is_err());
        for bad in [json!(-1), json!(MAX_MEMORY_MB + 1)] {
            assert!(
                Tool::Start
                    .request(args(json!({"old":"a","new":"b","memory_mb":bad})))
                    .is_err()
            );
        }

        for (value, expected) in [
            (json!({}), None),
            (json!({"memory_mb":0}), Some(0)),
            (json!({"memory_mb":4096}), Some(4096)),
            (json!({"memory_mb":MAX_MEMORY_MB}), Some(MAX_MEMORY_MB)),
        ] {
            let Request::Diff(request) = Tool::Diff.request(args(value)).unwrap() else {
                panic!("expected Diff request");
            };
            assert_eq!(request.memory_mb, expected);
        }
        for bad in [json!(-1), json!(MAX_MEMORY_MB + 1)] {
            assert!(Tool::Diff.request(args(json!({"memory_mb":bad}))).is_err());
        }
    }

    #[test]
    fn start_unifies_manifest_and_rejects_legacy_tool_argument() {
        let desc = Tool::Start.describe(false);
        assert!(desc["inputSchema"]["properties"].get("tool").is_none());
        assert!(desc["inputSchema"]["properties"].get("manifest").is_some());

        assert!(
            Tool::Start
                .request(args(json!({"tool":"inc","workspace":"migrated"})))
                .is_err()
        );

        let root = std::env::temp_dir();
        let Request::Start(named) = Tool::Start
            .request(args(json!({"manifest":"inc","workspace":"migrated"})))
            .unwrap()
        else {
            panic!("expected Start");
        };
        let StartFrom::Tool(opts) = named.request(&root).unwrap().from else {
            panic!("expected StartFrom::Tool");
        };
        assert_eq!(opts.tool, ToolSource::Installed("inc".into()));

        let Request::Start(local) = Tool::Start
            .request(args(
                json!({"manifest":"tool/ata-manifest.json","workspace":"migrated"}),
            ))
            .unwrap()
        else {
            panic!("expected Start");
        };
        let StartFrom::Tool(opts) = local.request(&root).unwrap().from else {
            panic!("expected StartFrom::Tool");
        };
        assert_eq!(
            opts.tool,
            ToolSource::Manifest(PathBuf::from("tool/ata-manifest.json"))
        );
    }
}
