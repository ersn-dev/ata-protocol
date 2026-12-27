//! `ata-mcp`: MCP server front-end offering the daily `ata` commands to agent harnesses.
//!
//! - `main`: stdio JSON-RPC loop, protocol handshake, and request routing.
//! - `tools`: the seven tools, their schemas, and the runtime function behind each.

mod tools;

use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use ata_types::json::parse_strict;
use serde_json::{Map, Value as Json, json};

const LATEST: &str = "2025-11-25";

struct RpcError {
    code: i32,
    message: String,
}

impl RpcError {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(-32602, message)
    }

    fn reply(self, id: Json) -> Json {
        json!({"jsonrpc":"2.0", "id":id, "error":{"code":self.code, "message":self.message}})
    }
}

type RpcResult = Result<Json, RpcError>;

pub(crate) enum ProjectMode {
    /// Strict single-project lock when `--project <path>` is passed.
    Pinned(PathBuf),
    /// Multi-project mode when started without `--project`: resolves per-call `project` or defaults to CWD.
    Dynamic(PathBuf),
}

fn dispatch(
    mode: &ProjectMode,
    initialized: &mut bool,
    method: &str,
    params: Option<Json>,
) -> RpcResult {
    let params = || match params {
        None => Ok(Map::new()),
        Some(Json::Object(params)) => Ok(params),
        Some(_) => Err(RpcError::invalid_params("params must be an object")),
    };
    match method {
        "initialize" => {
            let params = params()?;
            let version = match params.get("protocolVersion").and_then(Json::as_str) {
                Some("2025-06-18") => "2025-06-18",
                Some(_) => LATEST,
                None => return Err(RpcError::invalid_params("protocolVersion must be a string")),
            };
            let info = params.get("clientInfo");
            let name = info.and_then(|info| info["name"].as_str());
            let client_version = info.and_then(|info| info["version"].as_str());
            if name.is_none() || client_version.is_none() {
                return Err(RpcError::invalid_params(
                    "clientInfo requires name and version",
                ));
            }
            *initialized = true;
            Ok(json!({
                "protocolVersion":version,
                "capabilities":{"tools":{}},
                "serverInfo":{"name":"ata-mcp", "version":env!("CARGO_PKG_VERSION")},
                "instructions":ata_runtime::AGENT_RULES,
            }))
        }
        "notifications/initialized" | "ping" => {
            params()?;
            Ok(json!({}))
        }
        "tools/list" | "tools/call" if !*initialized => {
            Err(RpcError::new(-32002, "Initialize MCP before using tools"))
        }
        "tools/list" => {
            params()?;
            Ok(tools::list(mode))
        }
        "tools/call" => tools::call(mode, params()?),
        _ => Err(RpcError::new(-32601, format!("unknown method {method:?}"))),
    }
}

fn reply(mode: &ProjectMode, initialized: &mut bool, line: &[u8]) -> Option<Json> {
    let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
    let request = std::str::from_utf8(trimmed)
        .ok()
        .and_then(|line| parse_strict(line).ok());
    let Some(request) = request else {
        return Some(RpcError::new(-32700, "invalid JSON message").reply(Json::Null));
    };
    let invalid = || RpcError::new(-32600, "invalid JSON-RPC request").reply(Json::Null);
    let Json::Object(mut request) = request else {
        return Some(invalid());
    };
    let version = request.remove("jsonrpc");
    let method = request.remove("method");
    let id = request.remove("id");
    if version.as_ref().and_then(Json::as_str) != Some("2.0")
        || id
            .as_ref()
            .is_some_and(|id| !(id.is_string() || id.is_number()))
    {
        return Some(invalid());
    }
    let Some(Json::String(method)) = method else {
        return Some(invalid());
    };
    // Notifications get no reply and cannot invoke request-only operations.
    let id = id?;
    Some(
        match dispatch(mode, initialized, &method, request.remove("params")) {
            Ok(result) => json!({"jsonrpc":"2.0", "id":id, "result":result}),
            Err(error) => error.reply(id),
        },
    )
}

fn serve(mode: &ProjectMode, mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut initialized = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if let Some(reply) = reply(mode, &mut initialized, &line) {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

enum Startup {
    Version,
    Serve(ProjectMode),
}

fn startup(args: impl IntoIterator<Item = OsString>) -> Result<Startup, ExitCode> {
    let mut args = args.into_iter();
    let first = args.next();
    match first.as_deref().and_then(|arg| arg.to_str()) {
        None if first.is_none() => Ok(Startup::Serve(ProjectMode::Dynamic(PathBuf::from(".")))),
        Some("--version") if args.next().is_none() => Ok(Startup::Version),
        Some("--project") => match (args.next(), args.next()) {
            (Some(path), None) => Ok(Startup::Serve(ProjectMode::Pinned(path.into()))),
            _ => Err(ExitCode::from(2)),
        },
        _ => Err(ExitCode::from(2)),
    }
}

fn main() -> ExitCode {
    match startup(std::env::args_os().skip(1)) {
        Ok(Startup::Version) => {
            println!("ata-mcp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Startup::Serve(mode)) => match serve(&mode, io::stdin().lock(), io::stdout().lock()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ata-mcp: {error}");
                ExitCode::FAILURE
            }
        },
        Err(code) => {
            eprintln!("usage: ata-mcp [--project <path>] | ata-mcp --version");
            code
        }
    }
}
