//! One `run` step of the `command` driver: decoding the step, launching the program in the
//! scenario's run directory, capturing its output, and turning captures into point records.

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::Instant,
};

use ata_host::ProcessTree;
use ata_types::{
    json::serde_json::{Map, Value as Json, json},
    scenario::SCHEMA,
    value::{Data, Value},
};
use tempfile::TempDir;

use super::{
    Fault, MAX_CAPTURE, POLL,
    config::{Config, variable},
};
use crate::rpc::{INFRASTRUCTURE, Rpc, plain_extension};

impl Config {
    /// Launch the program for one step in `directory` and capture its output.
    pub(super) fn run(&self, directory: &Path, run: &Run) -> Result<Captured, Fault> {
        let mut command = Command::new(&self.executable);
        command
            .args(&self.arguments)
            .args(&run.args)
            .current_dir(directory)
            .env_clear()
            .envs(&self.env)
            .envs(run.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut tree = ProcessTree::spawn(&mut command).map_err(|err| {
            Rpc::new(
                INFRASTRUCTURE,
                format!("cannot start {}: {err}", self.executable.display()),
            )
        })?;
        let stdin = tree.stdin.take();
        let input = run.stdin.clone();
        let writer = thread::spawn(move || {
            if let Some(mut stdin) = stdin {
                // A program that exits without reading its input closes the pipe; that is its
                // behavior, not a driver failure.
                let _ = stdin.write_all(&input);
            }
        });
        let stdout = drain(tree.stdout.take());
        let stderr = drain(tree.stderr.take());
        let deadline = Instant::now() + self.timeout;
        let infrastructure =
            |err: io::Error| Rpc::new(INFRASTRUCTURE, format!("waiting for the program: {err}"));
        let status = loop {
            if let Some(status) = tree.try_finish().map_err(infrastructure)? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                tree.terminate().map_err(infrastructure)?;
                break None;
            }
            thread::sleep(POLL);
        };
        let _ = writer.join();
        let stdout = joined(stdout)?;
        let stderr = joined(stderr)?;
        let Some(status) = status else {
            return Err(Fault::Scenario(format!(
                "the program did not finish within {} s",
                self.timeout.as_secs()
            )));
        };
        let exit_code = exit_code(status).ok_or_else(|| {
            Fault::Scenario(format!("the program ended without an exit code: {status}"))
        })?;
        for (stream, (_, over)) in [("stdout", &stdout), ("stderr", &stderr)] {
            if *over {
                return Err(Fault::Scenario(format!(
                    "{stream} exceeds {MAX_CAPTURE} bytes"
                )));
            }
        }
        Ok(Captured {
            stdout: stdout.0,
            stderr: stderr.0,
            exit_code,
        })
    }

    /// The observation records of the `points` anchored after a step.
    pub(super) fn records(
        &self,
        id: &str,
        directory: &Path,
        captured: &Captured,
        points: &[(String, Vec<String>)],
    ) -> Result<Vec<Json>, Fault> {
        let mut files = None;
        let mut records = Vec::with_capacity(points.len());
        for (point, components) in points {
            let mut observation = Map::new();
            for component in components {
                let value = match component.as_str() {
                    "stdout" => bytes(captured.stdout.clone()),
                    "stderr" => bytes(captured.stderr.clone()),
                    "exit_code" => json!(captured.exit_code),
                    "files" => {
                        if files.is_none() {
                            files = Some(self.files(directory)?);
                        }
                        files.clone().expect("captured files")
                    }
                    other => {
                        return Err(Fault::Scenario(format!("unsupported component {other:?}")));
                    }
                };
                observation.insert(component.clone(), value);
            }
            records.push(json!({
                "schema": SCHEMA,
                "scenario_id": id,
                "point": point,
                "observation": observation,
            }));
        }
        Ok(records)
    }

    /// The declared output files present in `directory`, in declaration order.
    pub(super) fn files(&self, directory: &Path) -> Result<Json, Fault> {
        let mut entries = Vec::new();
        for (name, path) in &self.output_files {
            let path = directory.join(path);
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(Fault::Scenario(format!("output file {name:?}: {err}")));
                }
            };
            if !metadata.is_file() {
                return Err(Fault::Scenario(format!(
                    "output file {name:?} is not a regular file"
                )));
            }
            if metadata.len() > MAX_CAPTURE as u64 {
                return Err(Fault::Scenario(format!(
                    "output file {name:?} exceeds {MAX_CAPTURE} bytes"
                )));
            }
            let content = fs::read(&path)
                .map_err(|err| Fault::Scenario(format!("output file {name:?}: {err}")))?;
            entries.push((
                value(Data::String(name.clone())),
                value(Data::Bytes(content)),
            ));
        }
        Ok(value(Data::Map(entries)).to_json())
    }
}

/// One `run` step's input.
#[derive(Debug, Default)]
pub(super) struct Run {
    args: Vec<String>,
    stdin: Vec<u8>,
    env: Vec<(String, String)>,
}

pub(super) struct Captured {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit_code: i64,
}

/// Decode a step: `action` `"run"` and an input `$map` with `args`, optional `stdin` and `env`.
pub(super) fn read_step(step: &Json) -> Result<Run, String> {
    let step = step.as_object().ok_or("a step must be an object")?;
    for (key, value) in step {
        if !matches!(key.as_str(), "action" | "input") && !plain_extension(key, value, "step")? {
            return Err(format!("unexpected step member {key:?}"));
        }
    }
    if step.get("action").and_then(Json::as_str) != Some("run") {
        return Err("step action must be \"run\"".into());
    }
    let input = step.get("input").ok_or("a run step requires input")?;
    let input = Value::from_json(input).map_err(|err| format!("run input: {err}"))?;
    let Data::Map(entries) = input.data else {
        return Err("run input must be a $map".into());
    };
    let mut run = Run::default();
    let mut has_args = false;
    for (key, value) in entries {
        let Data::String(key) = key.data else {
            return Err("run input keys must be strings".into());
        };
        match (key.as_str(), value.data) {
            ("args", Data::List(items)) => {
                has_args = true;
                for item in items {
                    match item.data {
                        Data::String(arg) if !arg.contains('\0') => run.args.push(arg),
                        _ => return Err("args must be a list of strings without NUL".into()),
                    }
                }
            }
            ("stdin", Data::Bytes(bytes)) => run.stdin = bytes,
            ("env", Data::Map(vars)) => {
                for (name, value) in vars {
                    let (Data::String(name), Data::String(value)) = (name.data, value.data) else {
                        return Err("env must map strings to strings".into());
                    };
                    variable(&name, &value)?;
                    run.env.push((name, value));
                }
            }
            ("args" | "stdin" | "env", _) => {
                return Err(format!("run input {key:?} has the wrong type"));
            }
            _ => return Err(format!("unexpected run input key {key:?}")),
        }
    }
    if !has_args {
        return Err("run input requires args".into());
    }
    Ok(run)
}

pub(super) fn run_directory() -> Result<TempDir, Rpc> {
    tempfile::Builder::new()
        .prefix("ata-command-")
        .tempdir()
        .map_err(|err| {
            Rpc::new(
                INFRASTRUCTURE,
                format!("cannot create a run directory: {err}"),
            )
        })
}

type Drained = thread::JoinHandle<io::Result<(Vec<u8>, bool)>>;

/// Read a pipe to its end on its own thread, keeping at most [`MAX_CAPTURE`] bytes and whether
/// there were more.
fn drain(pipe: Option<impl Read + Send + 'static>) -> Drained {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let Some(pipe) = pipe else {
            return Ok((captured, false));
        };
        let mut limited = pipe.take(MAX_CAPTURE as u64 + 1);
        limited.read_to_end(&mut captured)?;
        let over = captured.len() > MAX_CAPTURE;
        if over {
            captured.truncate(MAX_CAPTURE);
            io::copy(&mut limited.into_inner(), &mut io::sink())?;
        }
        Ok((captured, over))
    })
}

fn joined(handle: Drained) -> Result<(Vec<u8>, bool), Rpc> {
    handle
        .join()
        .map_err(|_| Rpc::new(INFRASTRUCTURE, "output reader panicked"))?
        .map_err(|err| Rpc::new(INFRASTRUCTURE, format!("reading program output: {err}")))
}

/// The exit status as the profile reports it: the POSIX status, or Windows' unsigned 32-bit
/// exit code. `None` when the program ended without one (a POSIX signal).
fn exit_code(status: ExitStatus) -> Option<i64> {
    #[cfg(windows)]
    {
        status.code().map(|code| i64::from(code.cast_unsigned()))
    }
    #[cfg(not(windows))]
    {
        status.code().map(i64::from)
    }
}

fn value(data: Data) -> Value {
    Value { data, native: None }
}

pub(super) fn bytes(content: Vec<u8>) -> Json {
    value(Data::Bytes(content)).to_json()
}
