//! Tool operations: manifest composition of `discover`, `prepare` and `context` (`own`,
//! `default`, `refine`, `append`), the bounded command runner, the shipped `default`
//! operations (tool protocol §3.3, the host commands `ata operation discover|prepare`) and the
//! validation and stamping of tool contributions to the agent context.

use std::{
    env,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use ata_types::{
    contract::{Category, Path as PointPath},
    json::{
        canonical_json,
        serde_json::{self, Map, Value as Json, json},
        validate_plain,
    },
    scenario::is_name,
    sides::DiscoveredUnit,
};

use crate::{
    MANIFEST_FILE, ProcessTree, ToolSession,
    json::{self, Argv, Scope},
    manifest::{Bindings, Manifest, PreparedOutput, bindings},
    prerequisite::Pins,
    process::STRIPPED_ENV,
};

/// Raw stdout bound for one tool operation reply, including the wire envelope and any JSON
/// whitespace or escaping. Non-normative.
pub(crate) const MAX_REPLY_BYTES: u64 = 1024 * 1024;
const POLL: Duration = Duration::from_millis(1);

/// Run one operation command, writing `request` to its piped stdin when given. Its whole
/// process tree is killed on every exit path; a reply longer than `max_reply_bytes` fails the
/// operation and is never truncated.
pub(crate) fn run(
    command: &mut Command,
    operation: &str,
    request: Option<Json>,
    timeout: Duration,
    max_reply_bytes: u64,
) -> Result<Vec<u8>, String> {
    let start = Instant::now();
    let mut tree = ProcessTree::spawn(command)
        .map_err(|err| format!("cannot start {operation} command: {err}"))?;
    let result = exchange(&mut tree, request, start, timeout, max_reply_bytes);
    drop(tree);
    result.map_err(|err| format!("{operation}: {err}"))
}

fn exchange(
    tree: &mut ProcessTree,
    request: Option<Json>,
    start: Instant,
    timeout: Duration,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let input = request.map(|request| (tree.stdin.take().expect("piped stdin"), request));
    let output = tree.stdout.take().expect("piped stdout");
    let (finished, reply) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("ata-tool-operation".into())
        .spawn(move || {
            let wrote = input.map_or(Ok(()), |(mut input, request)| {
                serde_json::to_writer(&mut input, &request)
                    .and_then(|()| input.write_all(b"\n").map_err(serde_json::Error::io))
            });
            let mut bytes = Vec::new();
            let read = output.take(limit + 1).read_to_end(&mut bytes);
            let exceeded = bytes.len() as u64 > limit;
            let result = wrote
                .map_err(|err| format!("writing request: {err}"))
                .and_then(|()| {
                    read.map(|_| bytes)
                        .map_err(|err| format!("reading reply: {err}"))
                });
            let _ = finished.send((result, exceeded));
        })
        .map_err(|err| format!("cannot start command I/O: {err}"))?;

    let remaining = || timeout.saturating_sub(start.elapsed());
    let mut output = None;
    let mut status = None;
    loop {
        if output.is_none() {
            match reply.recv_timeout(remaining().min(POLL)) {
                Ok((_, true)) => return Err(format!("command reply exceeds {limit} bytes")),
                Ok((result, false)) => output = Some(result),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("command I/O has closed".into());
                }
            }
        } else {
            thread::sleep(remaining().min(POLL));
        }
        // Once the direct child exits, its tree is killed, so a descendant that inherited
        // stdout cannot hold the reply open until the deadline.
        if status.is_none() {
            status = tree
                .try_finish()
                .map_err(|err| format!("waiting for command: {err}"))?;
        }
        if let (Some(output), Some(status)) = (&mut output, status) {
            if !status.success() {
                return Err(format!("command exited with {status}"));
            }
            return std::mem::replace(output, Ok(Vec::new()));
        }
        if remaining().is_zero() {
            return Err(format!("command timed out after {timeout:?}"));
        }
    }
}

// The `default` operations answer one operation request with its reply envelope; a refusal is
// an `error` reply, never a nonzero exit.
struct Refusal {
    code: &'static str,
    message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

fn envelope(result: Result<Json, Refusal>) -> Json {
    match result {
        Ok(ok) => json!({ "ok": ok }),
        Err(Refusal { code, message }) => json!({"error": {"code": code, "message": message}}),
    }
}

/// Default `discover`: the units are the keys of the `scenario_pools` map of the manifest in
/// `directory` (the manifest directory, where the host runs operations).
pub fn discover(request: &[u8], directory: &Path) -> Json {
    envelope(read_request(request, "discover").and_then(|_| {
        let path = directory.join(MANIFEST_FILE);
        let manifest = json::read(&path)
            .and_then(|bytes| json::parse(&bytes))
            .map_err(|err| refuse("invalid_manifest", err))?;
        let pools = manifest
            .get("scenario_pools")
            .and_then(Json::as_object)
            .ok_or_else(|| {
                refuse(
                    "invalid_manifest",
                    format!("{} has no scenario_pools map", path.display()),
                )
            })?;
        let sources = manifest.get("sources").and_then(Json::as_object);
        let single_source = sources
            .filter(|s| s.len() == 1)
            .and_then(|s| s.keys().next())
            .map(String::as_str);
        let multi_source = sources.is_some_and(|s| s.len() > 1);
        let emit_objects = multi_source || pools.values().any(Json::is_object);
        let units = if emit_objects {
            let mut list = Vec::with_capacity(pools.len());
            for (unit, entry) in pools {
                let source = if let Some(obj) = entry.as_object() {
                    obj.get("source")
                        .and_then(Json::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            refuse(
                                "invalid_manifest",
                                format!("scenario_pools[{unit:?}] is missing source"),
                            )
                        })?
                } else if let Some(single) = single_source {
                    single
                } else {
                    return Err(refuse(
                        "invalid_manifest",
                        format!(
                            "scenario_pools[{unit:?}] must specify source when multiple sources are declared"
                        ),
                    ));
                };
                list.push(json!({"id": unit, "source": source}));
            }
            Json::Array(list)
        } else {
            json!(pools.keys().collect::<Vec<_>>())
        };
        Ok(json!({"units": units}))
    }))
}

/// Default `prepare`: run the optional `slots.build` argument vector in the session workspace,
/// then return `slots.artifacts` (none by default) and `slots.target_artifact` for the host to
/// validate and bind.
pub fn prepare(request: &[u8]) -> Json {
    envelope(read_request(request, "prepare").and_then(|request| {
        let workspace = request["session"]["workspace"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| {
                refuse(
                    "invalid_request",
                    "session.workspace must be an absolute path",
                )
            })?;
        let empty = Map::new();
        let slots = match request.get("slots") {
            None => &empty,
            Some(slots) => json::fields(
                slots,
                &[],
                &["build", "artifacts", "target_artifact", "env"],
                true,
            )
            .map_err(|err| refuse("invalid_slots", format!("prepare slots: {err}")))?,
        };
        let env = match slots.get("env") {
            None => Vec::new(),
            Some(env) => parse_env(env)?,
        };
        if let Some(build) = slots.get("build") {
            run_build(build, &env, workspace)?;
        }
        Ok(default_output(slots))
    }))
}

/// The payload of the default `prepare` for these slots.
fn default_output(slots: &Map<String, Json>) -> Json {
    let mut ok = json!({"artifacts": slots.get("artifacts").cloned().unwrap_or_else(|| json!({}))});
    if let Some(target) = slots.get("target_artifact") {
        ok["target_artifact"] = target.clone();
    }
    ok
}

fn read_request(request: &[u8], operation: &str) -> Result<Json, Refusal> {
    let request = json::parse(request).map_err(|err| refuse("invalid_request", err))?;
    if request["operation"] != operation {
        return Err(refuse(
            "invalid_request",
            format!("expected a {operation} request"),
        ));
    }
    Ok(request)
}

fn parse_env(env: &Json) -> Result<Vec<(&str, &str)>, Refusal> {
    let invalid = || {
        refuse(
            "invalid_slots",
            "prepare slots.env must be an object of string variables",
        )
    };
    let map = env.as_object().ok_or_else(invalid)?;
    let mut pairs = Vec::with_capacity(map.len());
    for (key, value) in map {
        if key.is_empty() || key.contains(['=', '\0']) {
            return Err(refuse(
                "invalid_slots",
                format!("prepare slots.env has invalid variable name {key:?}"),
            ));
        }
        let value = value
            .as_str()
            .filter(|v| !v.contains('\0'))
            .ok_or_else(invalid)?;
        pairs.push((key.as_str(), value));
    }
    Ok(pairs)
}

/// Run the build step directly, without a shell: a bare executable name searched on the
/// absolute `PATH` entries (tool protocol §2.4), arguments verbatim, the workspace as working
/// directory. Its stdout joins stderr so the reply stays the only stdout output.
fn run_build(build: &Json, env: &[(&str, &str)], workspace: &Path) -> Result<(), Refusal> {
    let invalid = || {
        refuse(
            "invalid_slots",
            "prepare slots.build must be a nonempty array of strings",
        )
    };
    let argv = build
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|arg| {
            arg.as_str()
                .filter(|arg| !arg.contains('\0'))
                .ok_or_else(invalid)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (name, arguments) = argv.split_first().ok_or_else(invalid)?;
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(refuse(
            "invalid_slots",
            format!("build executable {name:?} must be a bare command name"),
        ));
    }
    let program = json::search_path(name, &env::var_os("PATH").unwrap_or_default())
        .map_err(|err| refuse("build_failed", err))?;
    let mut command = Command::new(program);
    for name in STRIPPED_ENV {
        command.env_remove(name);
    }
    let status = command
        .args(arguments)
        .current_dir(workspace)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::from(io::stderr()))
        .status()
        .map_err(|err| refuse("build_failed", format!("build command {name:?}: {err}")))?;
    if !status.success() {
        return Err(refuse(
            "build_failed",
            format!("build command {name:?} exited with {status}"),
        ));
    }
    Ok(())
}

// Tool contributions to the agent context (`context` operation, ADR-018). The command returns
// optional `items` (without `id` or `source`, local categories), `text` (strings) and `data`
// (an object in the tool's namespace). The host stamps the source `tool:<name>`, deterministic
// ids, namespaced categories and data. A contribution is a suggestion, not evidence or an
// approval.
pub(crate) const MAX_CONTEXT_BYTES: usize = 64 * 1024;

const SEVERITIES: [&str; 3] = ["error", "warning", "info"];

pub(crate) fn check_context_size(payload: &Json) -> Result<(), String> {
    if canonical_json(payload)?.len() > MAX_CONTEXT_BYTES {
        return Err(format!(
            "canonical contribution exceeds {MAX_CONTEXT_BYTES} bytes"
        ));
    }
    Ok(())
}

pub(crate) fn validate(payload: &Json) -> Result<(), String> {
    let fields = json::fields(payload, &[], &["items", "text", "data"], false)?;
    if let Some(items) = fields.get("items") {
        for (index, item) in json::list(items, "items")?.iter().enumerate() {
            let members = json::fields(
                item,
                &["severity", "category", "message"],
                &["contract", "location", "evidence"],
                true,
            )?;
            let severity = json::text(&members["severity"], "item severity")?;
            let category = json::text(&members["category"], "item category")?;
            if !SEVERITIES.contains(&severity) || !is_name(category) {
                return Err(format!(
                    "context item {index}: invalid severity or category"
                ));
            }
            json::text(&members["message"], "item message")?;
            if let Some(location) = members.get("location") {
                validate_location(location)?;
            }
            if let Some(contract) = members.get("contract") {
                validate_contract(contract)?;
            }
            if let Some(evidence) = members.get("evidence") {
                validate_evidence(evidence)?;
            }
        }
    }
    if let Some(text) = fields.get("text")
        && !json::list(text, "text")?.iter().all(Json::is_string)
    {
        return Err("context text entries must be strings".into());
    }
    if fields.get("data").is_some_and(|data| !data.is_object()) {
        return Err("context data must be an object".into());
    }
    Ok(())
}

fn validate_location(location: &Json) -> Result<(), String> {
    let fields = json::fields(
        location,
        &[],
        &["scenario_id", "point", "path", "file", "line"],
        true,
    )?;
    if let Some(scenario) = fields.get("scenario_id") {
        json::text(scenario, "location scenario_id")?;
    }
    let observation = fields
        .get("point")
        .map(|observation| json::text(observation, "location point"))
        .transpose()?;
    if let Some(observation) = observation {
        if !is_name(observation) {
            return Err("invalid location point name".into());
        }
        if !fields.contains_key("scenario_id") {
            return Err("location point requires a scenario_id".into());
        }
    }
    if let Some(path) = fields.get("path") {
        let path = PointPath::parse(json::text(path, "location path")?)?;
        if observation != Some(path.point.as_str()) {
            return Err("location path must match its point".into());
        }
    }
    if let Some(file) = fields.get("file") {
        json::reply_path(json::text(file, "location file")?)?;
    }
    if let Some(line) = fields.get("line")
        && !line.as_u64().is_some_and(|line| line > 0)
    {
        return Err("location line must be a positive integer".into());
    }
    Ok(())
}

fn validate_contract(contract: &Json) -> Result<(), String> {
    let fields = json::fields(contract, &["category", "result"], &[], false)?;
    let category = json::text(&fields["category"], "contract category")?;
    let result = json::text(&fields["result"], "contract result")?;
    if ![
        Category::Preserve,
        Category::MustChange,
        Category::Excluded,
        Category::MayDiffer,
        Category::NewRequirement,
    ]
    .iter()
    .any(|known| known.as_str() == category)
    {
        return Err("invalid contract category".into());
    }
    if !matches!(
        result,
        "match" | "differs-as-allowed" | "meets-new-expectation" | "meets-requirement" | "mismatch"
    ) {
        return Err("invalid contract result".into());
    }
    Ok(())
}

fn validate_evidence(evidence: &Json) -> Result<(), String> {
    for entry in json::list(evidence, "evidence")? {
        let fields = json::fields(entry, &["kind", "value"], &[], false)?;
        let kind = json::text(&fields["kind"], "evidence kind")?;
        if !matches!(kind, "baseline" | "expectation" | "target") {
            return Err("invalid evidence kind".into());
        }
        let value = json::text(&fields["value"], "evidence value")?;
        let parsed =
            json::parse(value.as_bytes()).map_err(|err| format!("evidence value: {err}"))?;
        if canonical_json(&parsed)? != value {
            return Err("evidence value must be canonical JSON text".into());
        }
    }
    Ok(())
}

pub(crate) fn stamp(tool: &str, mut payload: Json) -> Result<Json, String> {
    validate(&payload)?;
    let fields = payload.as_object_mut().expect("validated contribution");
    let array = |value| match value {
        Some(Json::Array(items)) => items,
        None => Vec::new(),
        _ => unreachable!("validated array"),
    };
    let source = format!("tool:{tool}");
    let mut items = array(fields.remove("items"));
    items.sort_by_key(|item| {
        SEVERITIES
            .iter()
            .position(|severity| item["severity"] == *severity)
    });
    for (index, item) in items.iter_mut().enumerate() {
        item["id"] = json!(format!("{source}/context/{index}"));
        item["source"] = json!(source);
        item["category"] = json!(format!(
            "{source}/{}",
            item["category"].as_str().expect("validated category")
        ));
    }
    let text = array(fields.remove("text"))
        .into_iter()
        .map(|body| {
            Json::Object(Map::from_iter([
                ("source".into(), json!(source)),
                ("body".into(), body),
            ]))
        })
        .collect::<Vec<_>>();
    let mut data = Map::new();
    if let Some(value) = fields.remove("data") {
        data.insert(source, value);
    }
    Ok(Json::Object(Map::from_iter([
        ("items".into(), Json::Array(items)),
        ("text".into(), Json::Array(text)),
        ("data".into(), Json::Object(data)),
    ])))
}

pub(crate) const OPERATION_TIMEOUT: Duration = Duration::from_secs(300);
const CONTEXT_TIMEOUT: Duration = Duration::from_secs(30);

/// A tool operation entry: its composition and the `slots` every stage's request carries.
pub(crate) struct Operation {
    pub(crate) mode: Mode,
    pub(crate) slots: Json,
}

/// A tool operation's composition mode (tool protocol §3.2). `Append` is valid for `context` only.
pub(crate) enum Mode {
    Command(Argv),
    Refine { base: Argv, command: Argv },
    Append { base: Argv, path: PathBuf },
}

impl Operation {
    pub(crate) fn names_host(&self) -> bool {
        match &self.mode {
            Mode::Command(command) | Mode::Append { base: command, .. } => command.names_host(),
            Mode::Refine { base, command } => base.names_host() || command.names_host(),
        }
    }
}

/// Decode a one-object command reply: the `ok` payload, or the command's `error`.
pub(crate) fn reply(operation: &str, output: &[u8]) -> Result<Json, String> {
    let mut reply =
        json::parse(output).map_err(|err| format!("invalid {operation} reply: {err}"))?;
    let members = json::fields(&reply, &[], &["ok", "error"], true)?;
    json::validate_extensions(members)?;
    match (members.contains_key("ok"), members.get("error")) {
        (true, None) => Ok(reply["ok"].take()),
        (false, Some(error)) => {
            let error = json::fields(error, &["code", "message"], &[], true)?;
            validate_plain(&members["error"])?;
            let code = json::text(&error["code"], "operation error code")?;
            if !is_name(code) {
                return Err(format!("invalid {operation} error code {code:?}"));
            }
            let msg = json::text(&error["message"], "operation error message")?;
            Err(format!("{operation}: {code}: {msg}"))
        }
        _ => Err(format!(
            "{operation} reply must contain exactly one of ok or error"
        )),
    }
}

/// Parse an operation entry; `append` admits the context-only `refine` with `append`.
pub(crate) fn operation_entry(
    value: &Json,
    append: bool,
    directory: &Path,
    files: &Bindings,
    locks: &Bindings,
) -> Result<Operation, String> {
    let optional: &[&str] = if append {
        &["command", "base", "append", "slots"]
    } else {
        &["command", "base", "slots"]
    };
    let fields = json::fields(value, &["mode"], optional, true)?;
    let slots = fields.get("slots").cloned().unwrap_or_else(|| json!({}));
    if !slots.is_object() {
        return Err("operation slots must be an object".into());
    }
    let bound = || files.values().chain(locks.values());
    let scope = Scope {
        files: files
            .iter()
            .map(|(key, path)| (key.as_str(), path))
            .collect(),
        paths: locks.values().collect(),
        artifacts: None,
    };
    let command = |value| Argv::read(value, directory, &scope);
    let mode = match (
        fields["mode"].as_str(),
        fields.get("base"),
        fields.get("command"),
        fields.get("append"),
    ) {
        (Some("default" | "own"), None, Some(argv), None) => Mode::Command(command(argv)?),
        (Some("refine"), Some(base), Some(argv), None) => Mode::Refine {
            base: command(base)?,
            command: command(argv)?,
        },
        (Some("refine"), Some(base), None, Some(append)) => {
            let append = json::text(append, "append file")?;
            let path = json::manifest_path(directory, append)?;
            if !bound().any(|bound_path| *bound_path == path) {
                return Err(format!("append file {append:?} has no file binding"));
            }
            Mode::Append {
                base: command(base)?,
                path,
            }
        }
        _ if append => return Err("expected own/default with command, or refine with base and exactly one of command or append".into()),
        _ => return Err("expected own/default with command, or refine with base and command".into()),
    };
    Ok(Operation { mode, slots })
}

pub(crate) fn operation_request(operation: &str, session: &Json, unit: Option<&str>) -> Json {
    let mut request = json!({"operation":operation,"session":session});
    if let Some(unit) = unit {
        request["unit"] = json!(unit);
    }
    request
}

/// Validate a `prepare` payload: workspace-relative artifacts, possibly none (an interpreted
/// target executed in place), and an optional `target_artifact`. The artifact `.` is the whole
/// workspace.
pub(crate) fn prepared_output(reply: &Json) -> Result<PreparedOutput, String> {
    let result = json::fields(reply, &["artifacts"], &["target_artifact"], true)?;
    let artifacts = bindings(&result["artifacts"], |path| match path {
        "." => Ok(PathBuf::from(path)),
        _ => json::reply_path(path),
    })?;
    let target_artifact = match result.get("target_artifact") {
        None => None,
        Some(value) => {
            let key = json::text(value, "prepare target_artifact")?;
            if !is_name(key) {
                return Err(format!("invalid prepare target_artifact name {key:?}"));
            }
            if !artifacts.contains_key(key) {
                return Err(format!(
                    "prepare target_artifact {key:?} does not name a prepared artifact"
                ));
            }
            Some(key.to_owned())
        }
    };
    Ok(PreparedOutput {
        artifacts,
        target_artifact,
    })
}

fn read_append(path: &Path) -> Result<Json, String> {
    if !path.is_file() {
        return Err(format!(
            "append file {} is missing or not a regular file",
            path.display()
        ));
    }
    let read_error = |err| format!("reading append file {}: {err}", path.display());
    let limit = MAX_CONTEXT_BYTES;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(read_error)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() > limit {
        return Err(format!("append file exceeds {limit} bytes"));
    }
    let body = Json::String(
        String::from_utf8(bytes).map_err(|err| format!("append file must be UTF-8: {err}"))?,
    );
    if canonical_json(&body)?.len() + r#"{"text":[]}"#.len() > limit {
        return Err(format!(
            "canonical append contribution exceeds {limit} bytes"
        ));
    }
    Ok(body)
}

impl Manifest {
    pub(crate) fn discover(&self, session: &Json) -> Result<Vec<DiscoveredUnit>, String> {
        let no_pins = Pins::new();
        let parse_units = |reply: &Json| -> Result<Vec<DiscoveredUnit>, String> {
            let result = json::fields(reply, &["units"], &[], true)?;
            let single_source = (self.sources.len() == 1).then(|| {
                self.sources
                    .keys()
                    .next()
                    .expect("nonempty sources")
                    .as_str()
            });
            let mut units = Vec::new();
            for item in json::list(&result["units"], "discovered units")? {
                let (id, source) = if let Some(id) = item.as_str() {
                    let Some(source) = single_source else {
                        return Err(format!(
                            "discover returned bare unit {id:?} but manifest declares multiple sources"
                        ));
                    };
                    if id.is_empty() {
                        return Err("unit id must be a nonempty string".into());
                    }
                    (id.to_owned(), source.to_owned())
                } else if item.is_object() {
                    let obj = json::fields(item, &["id", "source"], &[], true)?;
                    let id = json::text(&obj["id"], "unit id")?.to_owned();
                    let source = json::text(&obj["source"], "unit source")?.to_owned();
                    if !self.sources.contains_key(&source) {
                        return Err(format!(
                            "discover returned undeclared source {source:?} for unit {id:?}"
                        ));
                    }
                    (id, source)
                } else {
                    return Err(
                        "discovered unit must be a string or {\"id\", \"source\"} object".into(),
                    );
                };
                let entry = self
                    .pools
                    .get(&id)
                    .ok_or_else(|| format!("no scenario pool for unit {id:?}"))?;
                if entry.source != source {
                    return Err(format!(
                        "discover reported source {source:?} for unit {id:?}, but scenario_pools assigns {:?}",
                        entry.source
                    ));
                }
                units.push(DiscoveredUnit { id, source });
            }
            Ok(units)
        };
        let request = operation_request("discover", session, None);
        let reply = self.compose("discover", &self.discover, request, &no_pins, |r| {
            parse_units(r).map(drop)
        })?;
        parse_units(&reply)
    }

    /// Run the target's `prepare`; `pins` are the target's checked prerequisites.
    pub(crate) fn prepare(
        &self,
        session: &Json,
        unit: &str,
        pins: &Pins,
    ) -> Result<PreparedOutput, String> {
        let request = operation_request("prepare", session, Some(unit));
        let check = |reply: &Json| prepared_output(reply).map(drop);
        prepared_output(&self.compose("prepare", &self.prepare, request, pins, check)?)
    }

    /// What the default `prepare` returns, told without running it. `None` when it has a build
    /// step, whose result the files on disk need not show, or when another command prepares the
    /// target.
    pub(crate) fn prepared_at_rest(&self) -> Result<Option<PreparedOutput>, String> {
        let slots = match &self.prepare {
            Operation {
                mode: Mode::Command(command),
                slots,
            } if command.is_host_command(&["operation", "prepare"]) => slots,
            _ => return Ok(None),
        };
        let slots = slots.as_object().expect("slots are an object");
        if slots.contains_key("build") {
            return Ok(None);
        }
        prepared_output(&default_output(slots)).map(Some)
    }

    pub(crate) fn context(
        &self,
        session: &ToolSession,
        unit: String,
        envelope: Json,
    ) -> Result<Option<Json>, String> {
        let Some(context) = &self.context else {
            return Ok(None);
        };
        let session = session.operation_input()?;
        let request = json!({
            "operation": "context", "session": session, "unit": unit, "agent_context": envelope
        });
        let payload = self.compose("context", context, request, &Pins::new(), |output| {
            check_context_size(output)?;
            validate(output)
        })?;
        check_context_size(&payload)?;
        stamp(&self.name, payload).map(Some)
    }

    /// Run an operation in its composition mode; every stage's request carries the entry's
    /// `slots`. `check` validates the default stage's output before a refinement sees it; the
    /// caller validates the returned payload. `pins` are the side's checked prerequisites.
    fn compose(
        &self,
        name: &str,
        operation: &Operation,
        mut request: Json,
        pins: &Pins,
        check: impl Fn(&Json) -> Result<(), String>,
    ) -> Result<Json, String> {
        request["slots"] = operation.slots.clone();
        let run = |command, request| self.invoke_request(name, command, request, pins);
        match &operation.mode {
            Mode::Command(command) => run(command, request),
            Mode::Refine { base, command } => {
                let output = run(base, request.clone())?;
                check(&output)?;
                let mut refinement = request;
                refinement["default_output"] = output;
                run(command, refinement)
            }
            Mode::Append { base, path } => {
                let body = read_append(path)?;
                let mut output = run(base, request)?;
                check(&output)?;
                output
                    .as_object_mut()
                    .expect("validated contribution")
                    .entry("text".to_owned())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .expect("validated text array")
                    .push(body);
                Ok(output)
            }
        }
    }

    fn invoke_request(
        &self,
        operation: &str,
        command: &Argv,
        request: Json,
        pins: &Pins,
    ) -> Result<Json, String> {
        self.ensure_current()?;
        let timeout = if operation == "context" {
            CONTEXT_TIMEOUT
        } else {
            OPERATION_TIMEOUT
        };
        let output = run(
            &mut command.command(
                &self.directory,
                &env::var_os("PATH").unwrap_or_default(),
                self.host.as_deref(),
                None,
                pins,
            )?,
            operation,
            Some(request),
            timeout,
            MAX_REPLY_BYTES,
        )?;
        let reply = reply(operation, &output)?;
        validate_plain(&reply)?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_deadline_covers_pipes_and_process_exit() {
        let closed = "import os, sys, time; sys.stdin.read(); os.close(1); time.sleep(5)";
        let sleeping = "import time; time.sleep(5)";
        let limit = Duration::from_millis(75);
        for (operation, script, request) in [
            ("discover", sleeping, Json::String("x".repeat(1 << 20))),
            ("prepare", closed, Json::Object(serde_json::Map::new())),
        ] {
            let err = run(
                Command::new("python3")
                    .args(["-c", script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
                operation,
                Some(request),
                limit,
                MAX_REPLY_BYTES,
            )
            .unwrap_err();
            assert_eq!(
                err,
                format!("{operation}: command timed out after {limit:?}")
            );
        }
    }

    #[cfg(unix)]
    mod process_tree {
        use std::{fs, path::Path};

        use super::*;
        use crate::process::dead_soon;

        /// Run `script` (which receives the temp dir as `$1` and writes the descendant's PID to
        /// `$1/pid`) and return the outcome with the descendant's PID.
        fn launch(
            script: &str,
            timeout: Duration,
            limit: u64,
        ) -> (Result<Vec<u8>, String>, String, Duration) {
            let dir = tempfile::tempdir().unwrap();
            let started = Instant::now();
            let result = run(
                Command::new("sh")
                    .args(["-c", script, "tool"])
                    .arg(dir.path())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
                "discover",
                Some(Json::Null),
                timeout,
                limit,
            );
            let elapsed = started.elapsed();
            let pid = fs::read_to_string(Path::new(dir.path()).join("pid")).unwrap();
            (result, pid.trim().to_owned(), elapsed)
        }

        const HOLDER: &str = r#"read line; sleep 30 & echo $! > "$1/pid"; "#;

        #[test]
        fn descendant_holding_stdout_does_not_turn_a_valid_reply_into_a_timeout() {
            let script = format!("{HOLDER} printf '{{\"ok\":{{}}}}'");
            let (result, pid, elapsed) = launch(&script, Duration::from_secs(20), 1024);
            assert_eq!(result.unwrap(), br#"{"ok":{}}"#);
            assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
            assert!(dead_soon(&pid), "descendant {pid} survived success");
        }

        #[test]
        fn timeout_kills_the_descendant() {
            let script = format!("{HOLDER} wait");
            let (result, pid, _) = launch(&script, Duration::from_millis(500), 1024);
            assert!(result.unwrap_err().contains("timed out"));
            assert!(dead_soon(&pid), "descendant {pid} survived timeout");
        }

        #[test]
        fn nonzero_exit_kills_the_descendant() {
            let script = format!("{HOLDER} exit 7");
            let (result, pid, elapsed) = launch(&script, Duration::from_secs(20), 1024);
            assert!(result.unwrap_err().contains("command exited with"));
            assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
            assert!(dead_soon(&pid), "descendant {pid} survived failure");
        }

        /// A descendant in its own session outlives the tree and keeps stdout open; the
        /// deadline still bounds the operation.
        #[cfg(target_os = "linux")]
        #[test]
        fn escaped_stdout_holder_cannot_outlast_the_deadline() {
            // The PID is written only after `setsid`, so the direct child exits after the escape.
            let script = r#"read line
                setsid sh -c 'echo $$ > "$1/pid"; exec sleep 30' sh "$1" &
                while [ ! -s "$1/pid" ]; do sleep 0.01; done
                printf '{"ok":{}}'"#;
            let (result, pid, elapsed) = launch(script, Duration::from_secs(1), 1024);
            let killed = Command::new("kill").arg(&pid).status().unwrap();
            assert!(killed.success(), "{pid} did not escape the tree");
            assert!(result.unwrap_err().contains("timed out"));
            assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
        }

        #[test]
        fn oversized_tool_reply_fails_and_kills_the_tree() {
            let script = format!("{HOLDER} head -c 100 /dev/zero; wait");
            let (result, pid, _) = launch(&script, Duration::from_secs(20), 99);
            assert_eq!(
                result.unwrap_err(),
                "discover: command reply exceeds 99 bytes"
            );
            assert!(dead_soon(&pid), "descendant {pid} survived overflow");
        }
    }

    mod defaults {
        use std::fs;

        use super::*;

        fn bytes(request: &Json) -> Vec<u8> {
            request.to_string().into_bytes()
        }

        fn code(reply: &Json) -> &str {
            reply["error"]["code"]
                .as_str()
                .unwrap_or_else(|| panic!("{reply}"))
        }

        #[test]
        fn discover_lists_the_scenario_pool_units() {
            let temp = tempfile::tempdir().unwrap();
            let request = bytes(&json!({"operation": "discover", "session": {}, "slots": {}}));
            assert_eq!(code(&discover(&request, temp.path())), "invalid_manifest");

            let manifest = temp.path().join(MANIFEST_FILE);
            fs::write(
                &manifest,
                r#"{"scenario_pools": {"b": "pool-b", "a": "pool-a"}}"#,
            )
            .unwrap();
            assert_eq!(
                discover(&request, temp.path()),
                json!({"ok": {"units": ["a", "b"]}})
            );
            let prepare_request = bytes(&json!({"operation": "prepare", "session": {}}));
            assert_eq!(
                code(&discover(&prepare_request, temp.path())),
                "invalid_request"
            );

            fs::write(&manifest, r#"{"scenario_pools": []}"#).unwrap();
            assert_eq!(code(&discover(&request, temp.path())), "invalid_manifest");
        }

        #[test]
        fn prepare_binds_declared_artifacts_after_the_build_step() {
            let workspace = tempfile::tempdir().unwrap();
            let request = |slots: Json| {
                prepare(&bytes(&json!({
                    "operation": "prepare",
                    "unit": "unit",
                    "session": {"workspace": workspace.path().to_str().unwrap()},
                    "slots": slots,
                })))
            };
            // An interpreted target executed in place: nothing to build, nothing bound.
            assert_eq!(request(json!({})), json!({"ok": {"artifacts": {}}}));

            let build = json!(["python3", "-c", "open('out.bin', 'w').write('built')"]);
            assert_eq!(
                request(json!({
                    "build": build,
                    "artifacts": {"target": "out.bin"},
                    "target_artifact": "target",
                })),
                json!({"ok": {"artifacts": {"target": "out.bin"}, "target_artifact": "target"}})
            );
            assert_eq!(
                fs::read_to_string(workspace.path().join("out.bin")).unwrap(),
                "built"
            );

            let failing = json!(["python3", "-c", "raise SystemExit(3)"]);
            let reply = request(json!({"build": failing, "artifacts": {"target": "out.bin"}}));
            assert_eq!(code(&reply), "build_failed");
            for (slots, expected) in [
                (json!({"build": ["./build.sh"]}), "invalid_slots"),
                (json!({"build": []}), "invalid_slots"),
                (json!({"build": "make"}), "invalid_slots"),
                (json!({"artifact": {"target": "out.bin"}}), "invalid_slots"),
                (
                    json!({"build": ["ata-no-such-build-command"]}),
                    "build_failed",
                ),
            ] {
                assert_eq!(code(&request(slots.clone())), expected, "{slots}");
            }
        }

        #[test]
        fn prepare_passes_slots_env_to_build_and_rejects_invalid_env() {
            let workspace = tempfile::tempdir().unwrap();
            let request = |slots: Json| {
                prepare(&bytes(&json!({
                    "operation": "prepare",
                    "unit": "unit",
                    "session": {"workspace": workspace.path().to_str().unwrap()},
                    "slots": slots,
                })))
            };

            let build = json!([
                "python3",
                "-c",
                "import os; open('env.txt', 'w').write(os.environ['ATA_PREPARE_TEST'])"
            ]);
            assert_eq!(
                request(json!({
                    "build": build,
                    "env": {"ATA_PREPARE_TEST": "configured-value"},
                    "artifacts": {"out": "env.txt"},
                })),
                json!({"ok": {"artifacts": {"out": "env.txt"}}})
            );
            assert_eq!(
                fs::read_to_string(workspace.path().join("env.txt")).unwrap(),
                "configured-value"
            );

            for slots in [
                json!({"env": "not-an-object"}),
                json!({"env": {"": "empty-key"}}),
                json!({"env": {"BAD=KEY": "val"}}),
                json!({"env": {"BAD\0KEY": "val"}}),
                json!({"env": {"KEY": "bad\0val"}}),
                json!({"env": {"KEY": 123}}),
            ] {
                assert_eq!(code(&request(slots.clone())), "invalid_slots", "{slots}");
            }
        }

        #[test]
        fn prepare_refuses_a_request_without_an_absolute_workspace() {
            for request in [
                json!({"operation": "prepare", "session": {"workspace": "relative"}}),
                json!({"operation": "prepare", "session": {}}),
                json!({"operation": "discover", "session": {"workspace": "/"}}),
            ] {
                assert_eq!(
                    code(&prepare(&bytes(&request))),
                    "invalid_request",
                    "{request}"
                );
            }
            assert_eq!(code(&prepare(b"not json")), "invalid_request");
        }
    }
}
