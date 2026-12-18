//! `ata-mcp`: MCP server front-end exposing the kernel API to agent harnesses.
//!
//! - `main`: stdio JSON-RPC loop, protocol handshake, and request routing.
//! - `tools`: tool catalog, schemas, argument parsing, and dispatch to the kernel API.

mod tools;

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ata_types::json::{digest, parse_strict};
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

type RpcResult = Result<tools::CallOutput, RpcError>;

struct Client {
    version: &'static str,
    info: Json,
}

impl Client {
    fn log_delivery(&self, path: &Path, delivery: &tools::ContextDelivery) -> io::Result<()> {
        let record = json!({
            "unit":delivery.unit,
            "envelope_digest":digest(&delivery.text),
            "protocol_version":self.version,
            "clientInfo":self.info,
        });
        let mut log = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(log, "{record}")?;
        Ok(())
    }
}

fn plain(result: Json) -> RpcResult {
    Ok(tools::CallOutput {
        result,
        delivery: None,
    })
}

pub(crate) enum ProjectMode {
    /// Strict single-project lock when `--project <path>` is passed.
    Pinned(PathBuf),
    /// Multi-project mode when started without `--project`: resolves per-call `project` or defaults to CWD.
    Dynamic(PathBuf),
}

fn dispatch(
    mode: &ProjectMode,
    client: &mut Option<Client>,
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
            let (Some(name), Some(client_version)) = (name, client_version) else {
                return Err(RpcError::invalid_params(
                    "clientInfo requires name and version",
                ));
            };
            *client = Some(Client {
                version,
                info: json!({"name":name,"version":client_version}),
            });
            plain(json!({
                "protocolVersion":version,
                "capabilities":{"tools":{}},
                "serverInfo":{"name":"ata-mcp", "version":env!("CARGO_PKG_VERSION")},
                "instructions":ata_runtime::launcher::AGENT_RULES,
            }))
        }
        "notifications/initialized" | "ping" => {
            params()?;
            plain(json!({}))
        }
        "tools/list" | "tools/call" if client.is_none() => {
            Err(RpcError::new(-32002, "Initialize MCP before using tools"))
        }
        "tools/list" => {
            params()?;
            plain(tools::list(mode))
        }
        "tools/call" => tools::call(mode, params()?),
        _ => Err(RpcError::new(-32601, format!("unknown method {method:?}"))),
    }
}

struct Reply {
    message: Json,
    delivery: Option<tools::ContextDelivery>,
}

impl Reply {
    fn plain(message: Json) -> Self {
        Self {
            message,
            delivery: None,
        }
    }
}

fn reply(mode: &ProjectMode, client: &mut Option<Client>, line: &[u8]) -> Option<Reply> {
    let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
    let request = std::str::from_utf8(trimmed)
        .ok()
        .and_then(|line| parse_strict(line).ok());
    let Some(request) = request else {
        return Some(Reply::plain(
            RpcError::new(-32700, "invalid JSON message").reply(Json::Null),
        ));
    };
    let invalid =
        || Reply::plain(RpcError::new(-32600, "invalid JSON-RPC request").reply(Json::Null));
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
        match dispatch(mode, client, &method, request.remove("params")) {
            Ok(output) => Reply {
                message: json!({"jsonrpc":"2.0", "id":id, "result":output.result}),
                delivery: output.delivery,
            },
            Err(error) => Reply::plain(error.reply(id)),
        },
    )
}

fn write_reply(
    output: &mut impl Write,
    delivery_log: Option<&Path>,
    client: Option<&Client>,
    reply: &Reply,
) -> io::Result<()> {
    serde_json::to_writer(&mut *output, &reply.message)?;
    output.write_all(b"\n")?;
    output.flush()?;
    if let (Some(path), Some(client), Some(delivery)) = (delivery_log, client, &reply.delivery)
        && let Err(error) = client.log_delivery(path, delivery)
    {
        eprintln!("ata-mcp: delivery log warning: {error}");
    }
    Ok(())
}

fn serve(mode: &ProjectMode, mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut client = None;
    let delivery_log = std::env::var_os("ATA_CONTEXT_DELIVERY_LOG").map(PathBuf::from);
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if let Some(reply) = reply(mode, &mut client, &line) {
            write_reply(
                &mut output,
                delivery_log.as_deref(),
                client.as_ref(),
                &reply,
            )?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_context_reply_with_structured_content_does_not_log_or_panic() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("delivery.jsonl");
        let client = Client {
            version: LATEST,
            info: json!({"name":"test", "version":"1"}),
        };
        // Carries structuredContent with no content[0].text; previously this panicked.
        let reply = Reply::plain(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"structuredContent": {"unit": "inc"}, "isError": false},
        }));
        let mut out = Vec::new();
        write_reply(&mut out, Some(&log), Some(&client), &reply).unwrap();
        assert!(!out.is_empty());
        assert!(
            !log.exists(),
            "non-context reply must not write delivery log"
        );
    }
}
