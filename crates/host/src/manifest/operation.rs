//! Tool operations: `discover`, `prepare` and `context` composed from their default, own or refined commands.

use super::*;
use crate::operation;

/// A tool operation entry: its composition and the `slots` every stage's request carries.
pub(super) struct Operation {
    mode: Mode,
    slots: Json,
}

/// A tool operation's composition mode (tool protocol §3.2). `Append` is valid for `context` only.
pub(super) enum Mode {
    Command(Argv),
    Refine { base: Argv, command: Argv },
    Append { base: Argv, path: PathBuf },
}

impl Operation {
    pub(super) fn names_host(&self) -> bool {
        match &self.mode {
            Mode::Command(command) | Mode::Append { base: command, .. } => command.names_host(),
            Mode::Refine { base, command } => base.names_host() || command.names_host(),
        }
    }
}

impl Manifest {
    pub(crate) fn discover(&self, session: &Json) -> Result<Vec<DiscoveredUnit>, String> {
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
        let reply = self.compose("discover", &self.discover, request, |r| {
            parse_units(r).map(drop)
        })?;
        parse_units(&reply)
    }

    pub(crate) fn prepare(&self, session: &Json, unit: &str) -> Result<PreparedOutput, String> {
        let request = operation_request("prepare", session, Some(unit));
        let check = |reply: &Json| prepared_output(reply).map(drop);
        prepared_output(&self.compose("prepare", &self.prepare, request, check)?)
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
        let request =
            json!({"operation":"context", "session":session, "unit":unit, "context":envelope});
        let payload = self.compose("context", context, request, |output| {
            contribution::check_context_size(output)?;
            contribution::validate(output)
        })?;
        contribution::check_context_size(&payload)?;
        contribution::stamp(&self.name, payload).map(Some)
    }

    /// Run an operation in its composition mode; every stage's request carries the entry's
    /// `slots`. `check` validates the default stage's output before a refinement sees it; the
    /// caller validates the returned payload.
    fn compose(
        &self,
        name: &str,
        operation: &Operation,
        mut request: Json,
        check: impl Fn(&Json) -> Result<(), String>,
    ) -> Result<Json, String> {
        request["slots"] = operation.slots.clone();
        let run = |command, request| self.invoke_request(name, command, request);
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
    ) -> Result<Json, String> {
        self.ensure_current()?;
        let timeout = if operation == "context" {
            CONTEXT_TIMEOUT
        } else {
            OPERATION_TIMEOUT
        };
        let output = operation::run(
            &mut command.command(
                &self.directory,
                &env::var_os("PATH").unwrap_or_default(),
                self.host.as_deref(),
                None,
            )?,
            operation,
            request,
            timeout,
            operation::MAX_REPLY_BYTES,
        )?;
        let reply = reply(operation, &output)?;
        validate_plain(&reply)?;
        Ok(reply)
    }
}

/// Parse an operation entry; `append` admits the context-only `refine` with `append`.
pub(super) fn operation_entry(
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

fn operation_request(operation: &str, session: &Json, unit: Option<&str>) -> Json {
    let mut request = json!({"operation":operation,"session":session});
    if let Some(unit) = unit {
        request["unit"] = json!(unit);
    }
    request
}

fn read_append(path: &Path) -> Result<Json, String> {
    if !path.is_file() {
        return Err(format!(
            "append file {} is missing or not a regular file",
            path.display()
        ));
    }
    let read_error = |err| format!("reading append file {}: {err}", path.display());
    let limit = contribution::MAX_CONTEXT_BYTES;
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

/// Decode a one-object command reply: the `ok` payload, or the command's `error`.
pub(super) fn reply(operation: &str, output: &[u8]) -> Result<Json, String> {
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

/// Validate a `prepare` payload: workspace-relative artifacts, possibly none (an interpreted
/// target executed in place), and an optional `target_artifact`.
pub(super) fn prepared_output(reply: &Json) -> Result<PreparedOutput, String> {
    let result = json::fields(reply, &["artifacts"], &["target_artifact"], true)?;
    let artifacts = bindings(&result["artifacts"], None, None)?;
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
