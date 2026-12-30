//! Input capture for `ata add --record` via an HTTP reverse proxy or a CLI shim.
//!
//! - `cli`: CLI shim capture (`ATA_RECORD_CMD` / safe `PATH` shim) and hidden `_record-exec`.
//! - `http`: pure-stdlib HTTP/1.1 reverse proxy capture and `http-sequence` scenario builder.

pub(crate) mod cli;
pub(crate) mod http;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{ExitCode, ExitStatus},
    sync::Mutex,
};

use ata_runtime::{
    RuntimeConfig,
    add::{AddRequest, Added, inspect_record_target},
    response,
    tool_log::{LoggedCommand, Outcome},
};
use ata_types::{
    api::ApiError,
    json::{
        canonical_json, parse_strict,
        serde_json::{Value as Json, json},
    },
    scenario::Scenario,
    value::{Data, Value},
};

use crate::{
    commands::{
        self,
        add::Add,
        tool_use::{Finished, logged},
    },
    invalid_request, io_failure,
    output::{Output, print},
};

/// Maximum captured request body or stdin size in bytes (4 MiB).
pub(crate) const MAX_CAPTURE: usize = 4 << 20;

const CLI_OBSERVED: [&str; 4] = ["stdout", "stderr", "exit_code", "changed_files"];

/// Result of a capture session (HTTP or CLI).
#[derive(Debug)]
pub(crate) struct CaptureOutcome {
    /// Deduplicated JSONL lines in first-seen order.
    pub(crate) lines: Vec<String>,
    /// Total number of captured events before deduplication.
    pub(crate) total: usize,
    /// Exit status of the one-shot `-- <cmd...>` if one was run.
    pub(crate) command_status: Option<ExitStatus>,
}

/// Thread-safe deduplicator that optionally flushes each new unique line to an `--out` file.
pub(crate) struct CaptureSink {
    inner: Mutex<SinkState>,
}

struct SinkState {
    seen: BTreeSet<String>,
    lines: Vec<String>,
    total: usize,
    file: Option<File>,
    error: Option<ApiError>,
}

impl CaptureSink {
    /// Create a sink; when `incremental_path` is `Some`, creates/truncates the file up front
    /// and flushes each unique line as it arrives.
    pub(crate) fn new(incremental_path: Option<&Path>) -> Result<Self, ApiError> {
        let file = match incremental_path {
            Some(path) => {
                let file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .map_err(|err| {
                        invalid_request(&format!("cannot open {}: {err}", path.display()))
                    })?;
                Some(file)
            }
            None => None,
        };
        Ok(Self {
            inner: Mutex::new(SinkState {
                seen: BTreeSet::new(),
                lines: Vec::new(),
                total: 0,
                file,
                error: None,
            }),
        })
    }

    /// Remember the first background I/O or encoding error so `finish()` propagates it.
    pub(crate) fn record_error(&self, err: ApiError) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.error.is_none() {
            state.error = Some(err);
        }
    }

    /// Record one JSONL line (either a scenario body or a CLI `ProgramInput` object).
    /// Returns `true` if the line was unique and added.
    pub(crate) fn push_line(&self, line: String) -> Result<bool, ApiError> {
        let key = dedup_key(&line)?;
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.total += 1;
        if !state.seen.insert(key) {
            return Ok(false);
        }
        if let Some(file) = state.file.as_mut()
            && let Err(err) = writeln!(file, "{line}").and_then(|()| file.flush())
        {
            let api_err = io_failure(err);
            if state.error.is_none() {
                state.error = Some(api_err.clone());
            }
            return Err(api_err);
        }
        state.lines.push(line);
        Ok(true)
    }

    /// Extract the deduplicated lines and total count, failing if any incremental write failed.
    pub(crate) fn finish(
        self,
        command_status: Option<ExitStatus>,
    ) -> Result<CaptureOutcome, ApiError> {
        let state = self
            .inner
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(err) = state.error {
            return Err(err);
        }
        Ok(CaptureOutcome {
            lines: state.lines,
            total: state.total,
            command_status,
        })
    }
}

/// Entry point for `ata add --record ...`.
pub(crate) fn run(
    project: PathBuf,
    options: Add,
    config: RuntimeConfig,
    output: &Output,
) -> Result<ExitCode, ApiError> {
    if options.is_generator() {
        return Err(invalid_request(
            "--record cannot be combined with --as generator",
        ));
    }
    let out_is_stdout = options.out.as_deref() == Some(Path::new("-"));
    if output.json && out_is_stdout {
        return Err(invalid_request(
            "--json cannot be combined with --out - (both write to stdout)",
        ));
    }

    let target = inspect_record_target(project.clone(), options.part.clone(), config.clone())?;
    let is_cli = target.is_generated;
    let is_http = !is_cli && (options.upstream.is_some() || target.driver.name == "http-sequence");

    if !is_http && !is_cli {
        return Err(invalid_request(&format!(
            "--record supports generated CLI migrations, http-sequence migrations, or an explicit --upstream URL (unit {:?} uses driver {:?})",
            target.part, target.driver.name
        )));
    }
    if is_cli {
        if options.sequence {
            return Err(invalid_request(
                "--sequence is only supported in HTTP capture mode",
            ));
        }
        if options.port.is_some() {
            return Err(invalid_request(
                "--port is only supported in HTTP capture mode",
            ));
        }
        if options.upstream.is_some() {
            return Err(invalid_request(
                "--upstream is only supported in HTTP capture mode",
            ));
        }
    }

    let incremental_out = match (&options.out, options.sequence) {
        (Some(path), false) if path != Path::new("-") => Some(path.as_path()),
        _ => None,
    };

    let outcome = if is_http {
        http::capture(
            &target,
            options.upstream.as_deref(),
            options.port.unwrap_or(0),
            options.sequence,
            &options.command,
            incremental_out,
        )?
    } else {
        cli::capture(&target, &options.command, incremental_out)?
    };

    if let Some(status) = outcome.command_status
        && !status.success()
    {
        if outcome.lines.is_empty() {
            return Err(invalid_request(&format!(
                "command exited with {status} and captured 0 inputs"
            )));
        }
        let _ = writeln!(
            io::stderr(),
            "Warning: command exited with {status}; processing {} captured input(s).",
            outcome.lines.len()
        );
    }

    let unique = outcome.lines.len();
    let repeated = outcome.total.saturating_sub(unique);

    if let Some(out_path) = &options.out {
        if out_is_stdout {
            let mut buf = String::new();
            for line in &outcome.lines {
                buf.push_str(line);
                buf.push('\n');
            }
            print(buf.as_bytes())?;
            let _ = writeln!(
                io::stderr(),
                "Captured {unique} unique input(s) ({} total) for {}.",
                outcome.total,
                target.part
            );
            return Ok(ExitCode::SUCCESS);
        }
        if incremental_out.is_none() {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(out_path)
                .map_err(|err| {
                    invalid_request(&format!("cannot write {}: {err}", out_path.display()))
                })?;
            for line in &outcome.lines {
                writeln!(file, "{line}").map_err(io_failure)?;
            }
            file.flush().map_err(io_failure)?;
        }
        let part = &target.part;
        let display = out_path.display().to_string();
        output.emit(
            || {
                json!({
                    "part": part,
                    "out": display,
                    "captured": outcome.total,
                    "unique": unique,
                    "repeated": repeated,
                })
            },
            |out| {
                let noun = if unique == 1 { "input" } else { "inputs" };
                write!(out, "Wrote {unique} unique {noun} to {display} for {part}")?;
                if repeated > 0 {
                    write!(out, " ({repeated} duplicate skipped)")?;
                }
                writeln!(out)?;
                writeln!(out, "Next: ata add {display} --part {part}")
            },
        )?;
        return Ok(ExitCode::SUCCESS);
    }

    if unique == 0 {
        let part = &target.part;
        output.emit(
            || {
                json!({
                    "part": part,
                    "captured": 0,
                    "added": 0,
                    "known": 0,
                    "repeated": 0,
                })
            },
            |out| writeln!(out, "Captured 0 inputs for {part}; nothing recorded."),
        )?;
        return Ok(ExitCode::SUCCESS);
    }

    let joined = outcome.lines.join("\n");
    let part_name = target.part;
    logged(LoggedCommand::Add, &project, &config, || {
        let request = AddRequest {
            part: Some(part_name.clone()),
            what: Added::Inputs(joined.clone()),
            files: Vec::new(),
        };
        let report = ata_runtime::add::add(project.clone(), request, config.clone())?;
        output.emit(
            || response::add(&report),
            |out| commands::add::show(out, &report),
        )?;
        Ok(Finished::of(Outcome::Ok, vec![report.part]))
    })
}

/// Compute the canonical `scenario_id` used to deduplicate captured JSONL lines.
///
/// Accepts either an ADR-016 scenario body (with `"steps"`) or a CLI `ProgramInput` object
/// (with `"args"`, optional `"stdin"`, optional `"env"`), producing the exact same `scenario_id`
/// that `ata add` computes.
pub(crate) fn dedup_key(line: &str) -> Result<String, ApiError> {
    let parsed = parse_strict(line)
        .map_err(|err| invalid_request(&format!("captured input is not valid JSON: {err}")))?;
    if parsed.get("steps").is_some() {
        let scenario = Scenario::from_body(parsed)
            .map_err(|err| invalid_request(&format!("captured scenario is invalid: {err}")))?;
        return Ok(scenario.scenario_id);
    }
    cli_line_scenario_id(&parsed)
}

/// Compute the canonical `scenario_id` for a CLI `ProgramInput` JSON line, matching
/// `ata_runtime::start::scenario`.
fn cli_line_scenario_id(parsed: &Json) -> Result<String, ApiError> {
    let obj = parsed
        .as_object()
        .ok_or_else(|| invalid_request("captured CLI input must be a JSON object"))?;
    let raw_args = obj
        .get("args")
        .and_then(Json::as_array)
        .ok_or_else(|| invalid_request("captured CLI input missing args array"))?;
    let mut args = Vec::with_capacity(raw_args.len());
    for item in raw_args {
        let text = item
            .as_str()
            .ok_or_else(|| invalid_request("captured CLI args must be strings"))?;
        args.push(Value {
            data: Data::String(text.to_owned()),
            native: None,
        });
    }
    let text = |s: &str| Value {
        data: Data::String(s.to_owned()),
        native: None,
    };
    let mut members = vec![(
        text("args"),
        Value {
            data: Data::List(args),
            native: None,
        },
    )];
    if let Some(stdin_val) = obj.get("stdin") {
        let bytes = match stdin_val {
            Json::String(s) => s.as_bytes().to_vec(),
            _ => match Value::from_json(stdin_val)
                .map_err(|err| invalid_request(&format!("invalid captured stdin: {err}")))?
                .data
            {
                Data::Bytes(bytes) => bytes,
                _ => {
                    return Err(invalid_request("captured stdin must be a string or $bytes"));
                }
            },
        };
        if !bytes.is_empty() {
            members.push((
                text("stdin"),
                Value {
                    data: Data::Bytes(bytes),
                    native: None,
                },
            ));
        }
    }
    if let Some(env_val) = obj.get("env") {
        let env_obj = env_val
            .as_object()
            .ok_or_else(|| invalid_request("captured env must be an object"))?;
        let mut sorted = BTreeMap::new();
        for (k, v) in env_obj {
            let val = v
                .as_str()
                .ok_or_else(|| invalid_request("captured env values must be strings"))?;
            sorted.insert(k.as_str(), val);
        }
        if !sorted.is_empty() {
            let entries = sorted
                .into_iter()
                .map(|(k, v)| (text(k), text(v)))
                .collect();
            members.push((
                text("env"),
                Value {
                    data: Data::Map(entries),
                    native: None,
                },
            ));
        }
    }
    let body = json!({
        "steps": [{
            "action": "run",
            "input": Value { data: Data::Map(members), native: None }.to_json(),
        }],
        "points": {"end": {"after_step": 0, "components": CLI_OBSERVED}},
    });
    let scenario = Scenario::from_body(body)
        .map_err(|err| invalid_request(&format!("captured CLI scenario invalid: {err}")))?;
    Ok(scenario.scenario_id)
}

/// Encode bytes as a JSON string when valid UTF-8, or ADR-015 `{"$bytes": "<base64>"}` otherwise.
pub(crate) fn encode_bytes_or_text(bytes: &[u8]) -> Json {
    match std::str::from_utf8(bytes) {
        Ok(text) => Json::String(text.to_owned()),
        Err(_) => Value {
            data: Data::Bytes(bytes.to_vec()),
            native: None,
        }
        .to_json(),
    }
}

/// Encode a canonical single-line JSON value.
pub(crate) fn canonical_line(value: &Json) -> Result<String, ApiError> {
    canonical_json(value)
        .map_err(|err| invalid_request(&format!("cannot encode captured JSON: {err}")))
}

/// Wait for a [`ata_host::ProcessTree`] to finish.
pub(crate) fn wait_process_tree(tree: &mut ata_host::ProcessTree) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = tree.try_finish()? {
            return Ok(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn dedup_matches_cli_and_scenario_bodies_and_flushes_incrementally() {
        let dir = std::env::temp_dir().join(format!("ata-record-sink-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let out_path = dir.join("out.jsonl");

        let sink = CaptureSink::new(Some(&out_path)).unwrap();
        assert!(sink.push_line(r#"{"args":["a","1"]}"#.into()).unwrap());
        // Duplicate with different whitespace / key ordering must deduplicate.
        assert!(!sink.push_line(r#"{ "args": ["a", "1"] }"#.into()).unwrap());
        // Different stdin is distinct.
        assert!(
            sink.push_line(r#"{"args":["a","1"],"stdin":"hi\n"}"#.into())
                .unwrap()
        );
        // Binary stdin encoded as $bytes matching UTF-8 "hi\n" has the same scenario_id.
        let b64_hi = Value {
            data: Data::Bytes(b"hi\n".to_vec()),
            native: None,
        }
        .to_json();
        let same_stdin = canonical_line(&json!({"args": ["a", "1"], "stdin": b64_hi})).unwrap();
        assert!(!sink.push_line(same_stdin).unwrap());

        // Incremental flush wrote the two unique lines immediately before finish().
        let flushed = fs::read_to_string(&out_path).unwrap();
        assert_eq!(flushed.lines().count(), 2);

        let outcome = sink.finish(None).unwrap();
        assert_eq!(outcome.total, 4);
        assert_eq!(outcome.lines.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sink_propagates_recorded_background_error_on_finish() {
        let sink = CaptureSink::new(None).unwrap();
        sink.record_error(invalid_request("disk full"));
        sink.record_error(invalid_request("second error ignored"));
        let err = sink.finish(None).unwrap_err();
        assert_eq!(err.message, "disk full");
    }

    #[test]
    fn dedup_key_handles_http_scenario_bodies() {
        let body_a = r#"{"points":{"done":{"after_step":0,"components":["result"]}},"steps":[{"action":"request","input":{"$map":[["method","GET"],["path","/items"]]}}]}"#;
        let body_b = r#"{"steps":[{"action":"request","input":{"$map":[["method","GET"],["path","/items"]]}}],"points":{"done":{"after_step":0,"components":["result"]}}}"#;
        let body_c = r#"{"steps":[{"action":"request","input":{"$map":[["method","GET"],["path","/other"]]}}],"points":{"done":{"after_step":0,"components":["result"]}}}"#;
        assert_eq!(dedup_key(body_a).unwrap(), dedup_key(body_b).unwrap());
        assert_ne!(dedup_key(body_a).unwrap(), dedup_key(body_c).unwrap());
    }
}
