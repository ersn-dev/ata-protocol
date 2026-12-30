//! Pure-stdlib HTTP/1.1 reverse proxy capture and `http-sequence` scenario builder.

use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use ata_drivers::builtin::http_sequence::{json_body_value, launch_app};
use ata_host::ProcessTree;
use ata_runtime::add::RecordTarget;
use ata_types::{
    api::ApiError,
    json::serde_json::{Value as Json, json},
    value::{Data, Value},
};

use super::{CaptureOutcome, CaptureSink, MAX_CAPTURE, canonical_line, wait_process_tree};
use crate::invalid_request;

const MAX_HEADER_LINE: usize = 64 * 1024;
const MAX_HEADERS: usize = 1024;
const MAX_PROXY_BODY: usize = 16 << 20;
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Transport and noise headers omitted from captured scenarios.
const IGNORED_CAPTURE_HEADERS: [&str; 12] = [
    "host",
    "content-length",
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "expect",
    "accept-encoding",
    "user-agent",
];

/// Hop-by-hop headers not forwarded verbatim to upstream.
const HOP_BY_HOP_REQUEST: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "content-length",
    "expect",
    "host",
];

/// Hop-by-hop headers stripped when relaying upstream responses back to clients.
const HOP_BY_HOP_RESPONSE: [&str; 4] = [
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
];

/// A parsed HTTP/1.x request captured by the reverse proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

/// Run an HTTP reverse-proxy capture session against either `--upstream` or the manifest app.
pub(crate) fn capture(
    target: &RecordTarget,
    upstream: Option<&str>,
    port: u16,
    sequence: bool,
    command: &[String],
    incremental_out: Option<&Path>,
) -> Result<CaptureOutcome, ApiError> {
    let (upstream_host, upstream_port, launched) = match upstream {
        Some(raw) => {
            let (host, port) = parse_upstream(raw)?;
            (host, port, None)
        }
        None => {
            let launched = launch_app(
                &target.root,
                &target.driver.slots,
                &target.driver.bindings,
                &target.driver.env,
            )
            .map_err(|err| invalid_request(&format!("failed to launch original app: {err}")))?;
            let port = launched.port();
            ("127.0.0.1".to_owned(), port, Some(launched))
        }
    };
    let observations = resolve_observations(
        &target.driver.observations,
        launched.as_ref().map(|app| app.observations()),
    );
    let _launched = launched;

    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|err| {
        invalid_request(&format!(
            "cannot bind HTTP proxy on 127.0.0.1:{port}: {err}"
        ))
    })?;
    let proxy_port = listener
        .local_addr()
        .map_err(|err| invalid_request(&format!("cannot read proxy address: {err}")))?
        .port();

    let sink = Arc::new(CaptureSink::new(incremental_out)?);
    let seq_steps: Arc<Mutex<Vec<Json>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));

    let accept_handle = spawn_proxy_loop(
        listener,
        upstream_host,
        upstream_port,
        observations.clone(),
        sequence,
        Arc::clone(&sink),
        Arc::clone(&seq_steps),
        Arc::clone(&stop),
    );

    let command_result: Result<Option<std::process::ExitStatus>, ApiError> = if !command.is_empty()
    {
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .env("ATA_RECORD_URL", format!("http://127.0.0.1:{proxy_port}"))
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        match ProcessTree::spawn(&mut cmd) {
            Ok(mut tree) => wait_process_tree(&mut tree).map(Some).map_err(|err| {
                invalid_request(&format!("failed waiting for {:?}: {err}", command[0]))
            }),
            Err(err) => Err(invalid_request(&format!(
                "failed to start {:?}: {err}",
                command[0]
            ))),
        }
    } else {
        let _ = writeln!(
            io::stderr(),
            "Recording HTTP traffic on http://127.0.0.1:{proxy_port} (Press Enter or close stdin to stop)"
        );
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
        Ok(None)
    };

    stop_proxy(&stop, proxy_port);
    let _ = accept_handle.join();
    let command_status = command_result?;

    if sequence {
        let steps = seq_steps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !steps.is_empty() {
            let scenario = build_sequence_scenario(&steps, &observations);
            let line = canonical_line(&scenario)?;
            sink.push_line(line)?;
        }
    }

    let sink = Arc::try_unwrap(sink)
        .unwrap_or_else(|_| unreachable!("proxy threads joined before unwrap"));
    sink.finish(command_status)
}

fn resolve_observations(declared: &[String], launched: Option<Vec<String>>) -> Vec<String> {
    if !declared.is_empty() {
        return declared.to_vec();
    }
    if let Some(obs) = launched
        && !obs.is_empty()
    {
        return obs;
    }
    vec!["result".to_owned()]
}

#[allow(clippy::too_many_arguments)]
fn spawn_proxy_loop(
    listener: TcpListener,
    upstream_host: String,
    upstream_port: u16,
    observations: Vec<String>,
    sequence: bool,
    sink: Arc<CaptureSink>,
    seq_steps: Arc<Mutex<Vec<Json>>>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut handlers = Vec::new();
        for stream in listener.incoming() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let Ok(stream) = stream else {
                continue;
            };
            let host = upstream_host.clone();
            let obs = observations.clone();
            let sink = Arc::clone(&sink);
            let seq_steps = Arc::clone(&seq_steps);
            handlers.push(thread::spawn(move || {
                let _ = handle_connection(
                    stream,
                    &host,
                    upstream_port,
                    &obs,
                    sequence,
                    &sink,
                    &seq_steps,
                );
            }));
        }
        for handle in handlers {
            let _ = handle.join();
        }
    })
}

fn stop_proxy(stop: &AtomicBool, proxy_port: u16) {
    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(("127.0.0.1", proxy_port));
}

fn handle_connection(
    client: TcpStream,
    upstream_host: &str,
    upstream_port: u16,
    observations: &[String],
    sequence: bool,
    sink: &CaptureSink,
    seq_steps: &Mutex<Vec<Json>>,
) -> io::Result<()> {
    let _ = client.set_read_timeout(Some(IO_TIMEOUT));
    let _ = client.set_write_timeout(Some(IO_TIMEOUT));
    let mut writer = client.try_clone()?;
    let mut reader = BufReader::new(client);

    let Some(req) = parse_http_request(&mut reader, &mut writer)? else {
        return Ok(());
    };

    let step = request_to_step(&req);
    if sequence {
        seq_steps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(step);
    } else {
        let scenario = build_single_scenario(step, observations);
        match canonical_line(&scenario) {
            Ok(line) => {
                if let Err(err) = sink.push_line(line) {
                    sink.record_error(err);
                }
            }
            Err(err) => sink.record_error(err),
        }
    }

    match forward_to_upstream(&req, upstream_host, upstream_port) {
        Ok(resp) => relay_response(&mut writer, &req.method, &resp),
        Err(err) => {
            let body = format!("Bad Gateway: {err}");
            let header = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            writer.write_all(header.as_bytes())?;
            writer.write_all(body.as_bytes())?;
            writer.flush()
        }
    }
}

/// Parse an upstream URL such as `http://127.0.0.1:3000`, `http://localhost:3000`, or `127.0.0.1:3000`.
pub(crate) fn parse_upstream(raw: &str) -> Result<(String, u16), ApiError> {
    if raw.contains(['\r', '\n']) {
        return Err(invalid_request(&format!(
            "--upstream must not contain line breaks, got {raw:?}"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_request("--upstream cannot be empty"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(invalid_request(&format!(
            "--upstream must not contain whitespace, got {raw:?}"
        )));
    }
    let rest = if let Some(after) = trimmed.strip_prefix("http://") {
        after
    } else if trimmed.contains("://") {
        return Err(invalid_request(&format!(
            "--upstream must use http:// scheme, got {raw:?}"
        )));
    } else {
        trimmed
    };
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() {
        return Err(invalid_request(&format!(
            "empty host in --upstream {raw:?}"
        )));
    }
    if authority.contains('@') {
        return Err(invalid_request(&format!(
            "--upstream must not contain userinfo, got {raw:?}"
        )));
    }
    if authority.contains('/') || authority.contains('?') || authority.contains('#') {
        return Err(invalid_request(&format!(
            "--upstream must be host[:port] without a path, got {raw:?}"
        )));
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let (host, tail) = after_open
            .split_once(']')
            .ok_or_else(|| invalid_request(&format!("invalid IPv6 --upstream {raw:?}")))?;
        if host.is_empty() {
            return Err(invalid_request(&format!(
                "empty host in --upstream {raw:?}"
            )));
        }
        let port = match tail {
            "" => 80,
            t => {
                let p = t
                    .strip_prefix(':')
                    .ok_or_else(|| invalid_request(&format!("invalid --upstream {raw:?}")))?;
                parse_port(p, raw)?
            }
        };
        return Ok((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port_str)) => {
            if host.is_empty() {
                return Err(invalid_request(&format!(
                    "empty host in --upstream {raw:?}"
                )));
            }
            Ok((host.to_owned(), parse_port(port_str, raw)?))
        }
        None => Ok((authority.to_owned(), 80)),
    }
}

fn parse_port(port_str: &str, raw: &str) -> Result<u16, ApiError> {
    let port: u16 = port_str
        .parse()
        .map_err(|_| invalid_request(&format!("invalid port in --upstream {raw:?}")))?;
    if port == 0 {
        return Err(invalid_request(&format!(
            "port in --upstream must be non-zero, got {raw:?}"
        )));
    }
    Ok(port)
}

/// Normalize an HTTP request target into origin-form starting with `/`.
pub(crate) fn normalize_target(raw: &str) -> io::Result<String> {
    if raw.is_empty() || raw.contains(['\r', '\n']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid HTTP request target",
        ));
    }
    let lowered = raw.to_ascii_lowercase();
    if lowered.starts_with("http://") || lowered.starts_with("https://") {
        let after_scheme = raw.split_once("://").map_or("", |(_, rest)| rest);
        let path = match after_scheme.find(['/', '?']) {
            Some(idx) if after_scheme.as_bytes()[idx] == b'/' => &after_scheme[idx..],
            Some(idx) => return Ok(format!("/{}", &after_scheme[idx..])),
            None => "/",
        };
        return Ok(path.to_owned());
    }
    if raw == "*" {
        return Ok("/".to_owned());
    }
    if raw.starts_with('/') {
        return Ok(raw.to_owned());
    }
    Ok(format!("/{raw}"))
}

/// Parse one HTTP/1.x request from `reader`, replying `100 Continue` on `client_writer` if needed.
pub(crate) fn parse_http_request(
    reader: &mut impl BufRead,
    client_writer: &mut impl Write,
) -> io::Result<Option<CapturedRequest>> {
    let Some(request_line) = read_limited_line(reader, MAX_HEADER_LINE)? else {
        return Ok(None);
    };
    let line = trim_line_ending(&request_line)?;
    if line.is_empty() {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP method"))?;
    let raw_target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP target"))?;
    let _version = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP version"))?;

    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid HTTP method",
        ));
    }
    let method = method.to_ascii_uppercase();
    let path = normalize_target(raw_target)?;

    let headers = read_headers(reader)?;

    let expect_continue = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("expect") && v.to_ascii_lowercase().contains("100-continue")
    });
    if expect_continue {
        client_writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        client_writer.flush()?;
    }

    let is_chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let content_length = parse_content_length(&headers, is_chunked)?;

    if let Some(len) = content_length
        && len > MAX_PROXY_BODY
    {
        let _ = client_writer.write_all(
            b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let _ = client_writer.flush();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request body exceeds maximum proxy size",
        ));
    }

    let body = if is_chunked {
        match read_chunked_body(reader, MAX_PROXY_BODY) {
            Ok(body) => body,
            Err(err) if err.to_string().contains("exceeds maximum") => {
                let _ = client_writer.write_all(
                    b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = client_writer.flush();
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(CapturedRequest {
        method,
        path,
        headers,
        body,
    }))
}

struct UpstreamResponse {
    status_line: String,
    status_code: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn forward_to_upstream(
    req: &CapturedRequest,
    host: &str,
    port: u16,
) -> io::Result<UpstreamResponse> {
    let mut stream = TcpStream::connect((host, port))?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut head = format!("{} {} HTTP/1.1\r\n", req.method, req.path);
    head.push_str(&format!("Host: {}\r\n", format_host_header(host, port)));
    for (name, value) in &req.headers {
        let lower = name.to_ascii_lowercase();
        if HOP_BY_HOP_REQUEST.contains(&lower.as_str()) {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
        head.push_str(&format!("Content-Length: {}\r\n", req.body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");

    stream.write_all(head.as_bytes())?;
    if !req.body.is_empty() {
        stream.write_all(&req.body)?;
    }
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let status_line_raw = read_limited_line(&mut reader, MAX_HEADER_LINE)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "empty upstream response"))?;
    let status_line = trim_line_ending(&status_line_raw)?.to_owned();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid upstream status line")
        })?;

    let headers = read_headers(&mut reader)?;
    let no_body = req.method == "HEAD"
        || status_code == 204
        || status_code == 304
        || (100..200).contains(&status_code);

    let is_chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let content_length = if no_body {
        None
    } else {
        parse_content_length(&headers, is_chunked)?
    };

    let body = if no_body {
        Vec::new()
    } else if is_chunked {
        read_chunked_body(&mut reader, MAX_PROXY_BODY)?
    } else if let Some(len) = content_length {
        if len > MAX_PROXY_BODY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response body exceeds maximum proxy size",
            ));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .by_ref()
            .take((MAX_PROXY_BODY + 1) as u64)
            .read_to_end(&mut buf)?;
        if buf.len() > MAX_PROXY_BODY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response body exceeds maximum proxy size",
            ));
        }
        buf
    };

    Ok(UpstreamResponse {
        status_line,
        status_code,
        headers,
        body,
    })
}

fn relay_response(
    writer: &mut impl Write,
    method: &str,
    resp: &UpstreamResponse,
) -> io::Result<()> {
    let mut head = format!("{}\r\n", resp.status_line);
    for (name, value) in &resp.headers {
        let lower = name.to_ascii_lowercase();
        if HOP_BY_HOP_RESPONSE.contains(&lower.as_str()) {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let no_body = method == "HEAD"
        || resp.status_code == 204
        || resp.status_code == 304
        || (100..200).contains(&resp.status_code);
    if !no_body {
        head.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");

    writer.write_all(head.as_bytes())?;
    if !no_body && !resp.body.is_empty() {
        writer.write_all(&resp.body)?;
    }
    writer.flush()
}

fn format_host_header(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn parse_content_length(
    headers: &[(String, String)],
    is_chunked: bool,
) -> io::Result<Option<usize>> {
    let mut parsed: Option<usize> = None;
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if is_chunked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "conflicting Transfer-Encoding and Content-Length headers",
            ));
        }
        for part in value.split(',') {
            let len = part.trim().parse::<usize>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header")
            })?;
            if let Some(prev) = parsed
                && prev != len
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "conflicting duplicate Content-Length headers",
                ));
            }
            parsed = Some(len);
        }
    }
    Ok(parsed)
}

fn read_headers(reader: &mut impl BufRead) -> io::Result<Vec<(String, String)>> {
    let mut headers = Vec::new();
    for _ in 0..MAX_HEADERS {
        let Some(raw) = read_limited_line(reader, MAX_HEADER_LINE)? else {
            break;
        };
        let line = trim_line_ending(&raw)?;
        if line.is_empty() {
            return Ok(headers);
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed HTTP header line",
            ));
        };
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "too many HTTP headers",
    ))
}

fn read_chunked_body(reader: &mut impl BufRead, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let raw_size = read_limited_line(reader, MAX_HEADER_LINE)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated chunk size"))?;
        let size_line = trim_line_ending(&raw_size)?;
        let size_token = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_token, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if size == 0 {
            // Consume optional trailer headers until the terminating blank line.
            let mut trailer_count = 0usize;
            while let Some(trailer) = read_limited_line(reader, MAX_HEADER_LINE)? {
                if trim_line_ending(&trailer)?.is_empty() {
                    break;
                }
                trailer_count += 1;
                if trailer_count > MAX_HEADERS {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "too many HTTP trailer headers",
                    ));
                }
            }
            break;
        }
        let start = body.len();
        let new_len = start.checked_add(size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked body exceeds maximum proxy size",
            )
        })?;
        if new_len > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked body exceeds maximum proxy size",
            ));
        }
        body.resize(new_len, 0);
        reader.read_exact(&mut body[start..])?;
        let crlf = read_limited_line(reader, 16)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing chunk CRLF"))?;
        if !trim_line_ending(&crlf)?.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid chunk terminator",
            ));
        }
    }
    Ok(body)
}

fn read_limited_line(reader: &mut impl BufRead, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP line exceeds limit",
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let take = available.len();
        if buf.len() + take > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP line exceeds limit",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(take);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 HTTP header line"))
}

fn trim_line_ending(line: &str) -> io::Result<&str> {
    let without_lf = line.strip_suffix('\n').unwrap_or(line);
    let without_crlf = without_lf.strip_suffix('\r').unwrap_or(without_lf);
    if without_crlf.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bare CR in HTTP header line",
        ));
    }
    Ok(without_crlf)
}

/// Convert a captured HTTP request into an `http-sequence` scenario step JSON object.
pub(crate) fn request_to_step(req: &CapturedRequest) -> Json {
    let mut filtered: BTreeMap<String, String> = BTreeMap::new();
    let mut content_type: Option<String> = None;

    for (name, value) in &req.headers {
        let lower = name.to_ascii_lowercase();
        if lower == "content-type" {
            content_type = Some(value.clone());
        }
        if IGNORED_CAPTURE_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if !is_header_name(&lower) || value.contains(['\r', '\n']) {
            continue;
        }
        filtered
            .entry(lower)
            .and_modify(|existing| {
                existing.push_str(", ");
                existing.push_str(value);
            })
            .or_insert_with(|| value.clone());
    }

    let mut entries: Vec<Json> = vec![json!(["method", req.method]), json!(["path", req.path])];

    if !filtered.is_empty() {
        let hdrs: Vec<Json> = filtered.into_iter().map(|(k, v)| json!([k, v])).collect();
        entries.push(json!(["headers", {"$map": hdrs}]));
    }

    if !req.body.is_empty() {
        let capped = &req.body[..req.body.len().min(MAX_CAPTURE)];
        let is_json_ct = content_type.as_deref().is_some_and(is_json_media_type);
        let body_json = if is_json_ct {
            std::str::from_utf8(capped)
                .ok()
                .and_then(json_body_value)
                .filter(|val| !val.is_null())
                .unwrap_or_else(|| {
                    Value {
                        data: Data::Bytes(capped.to_vec()),
                        native: None,
                    }
                    .to_json()
                })
        } else {
            Value {
                data: Data::Bytes(capped.to_vec()),
                native: None,
            }
            .to_json()
        };
        entries.push(json!(["body", body_json]));
    }

    json!({
        "action": "request",
        "input": { "$map": entries }
    })
}

/// Build a single-step `http-sequence` scenario body.
pub(crate) fn build_single_scenario(step: Json, observations: &[String]) -> Json {
    json!({
        "steps": [step],
        "points": {
            "done": {
                "after_step": 0,
                "components": observations,
            }
        }
    })
}

/// Build a multi-step `http-sequence` scenario body combining all captured steps.
pub(crate) fn build_sequence_scenario(steps: &[Json], observations: &[String]) -> Json {
    let mut points = ata_types::json::serde_json::Map::new();
    let last = steps.len().saturating_sub(1);
    for idx in 0..last {
        points.insert(
            format!("s{idx}"),
            json!({
                "after_step": idx,
                "components": ["result"],
            }),
        );
    }
    points.insert(
        "done".to_owned(),
        json!({
            "after_step": last,
            "components": observations,
        }),
    );
    json!({
        "steps": steps,
        "points": points,
    })
}

fn is_json_media_type(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

fn is_header_name(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|b| {
            matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
                    | b'-'
                    | b'0'..=b'9'
                    | b'a'..=b'z'
            )
        })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use ata_types::scenario::Scenario;

    use super::*;

    #[test]
    fn parse_upstream_handles_valid_and_invalid_urls() {
        assert_eq!(
            parse_upstream("http://127.0.0.1:3000").unwrap(),
            ("127.0.0.1".into(), 3000)
        );
        assert_eq!(
            parse_upstream("http://localhost:8080/").unwrap(),
            ("localhost".into(), 8080)
        );
        assert_eq!(
            parse_upstream("127.0.0.1:9000").unwrap(),
            ("127.0.0.1".into(), 9000)
        );
        assert_eq!(
            parse_upstream("http://localhost").unwrap(),
            ("localhost".into(), 80)
        );
        assert_eq!(
            parse_upstream("http://[::1]:4000").unwrap(),
            ("::1".into(), 4000)
        );
        assert!(parse_upstream("https://127.0.0.1:3000").is_err());
        assert!(parse_upstream("http://127.0.0.1:0").is_err());
        assert!(parse_upstream("http://127.0.0.1:3000/api").is_err());
        assert!(parse_upstream("").is_err());
        assert!(parse_upstream("http://").is_err());
        assert!(parse_upstream("http:///").is_err());
        assert!(parse_upstream("http://user:pass@127.0.0.1:3000").is_err());
        assert!(parse_upstream("http://127.0.0.1:3000\r\nX-Inject: 1").is_err());
        assert!(parse_upstream("http://local host:3000").is_err());
    }

    #[test]
    fn host_header_brackets_ipv6_and_observations_prefer_manifest() {
        assert_eq!(format_host_header("127.0.0.1", 3000), "127.0.0.1:3000");
        assert_eq!(format_host_header("::1", 4000), "[::1]:4000");
        assert_eq!(
            resolve_observations(
                &["result".into(), "changed_files".into()],
                Some(vec![
                    "result".into(),
                    "files".into(),
                    "changed_files".into()
                ])
            ),
            vec!["result", "changed_files"]
        );
        assert_eq!(
            resolve_observations(&[], Some(vec!["result".into(), "changed_files".into()])),
            vec!["result", "changed_files"]
        );
        assert_eq!(resolve_observations(&[], None), vec!["result"]);
    }

    #[test]
    fn parse_request_rejects_oversized_smuggled_and_bare_cr_inputs() {
        // Content-Length > MAX_PROXY_BODY returns 413 and fails.
        let big = format!(
            "POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            MAX_PROXY_BODY + 1
        );
        let mut out = Vec::new();
        assert!(parse_http_request(&mut Cursor::new(big.as_bytes()), &mut out).is_err());
        assert!(String::from_utf8(out).unwrap().starts_with("HTTP/1.1 413"));

        // Conflicting duplicate Content-Length.
        let dup = b"POST /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab";
        assert!(parse_http_request(&mut Cursor::new(&dup[..]), &mut Vec::new()).is_err());

        // Simultaneous Transfer-Encoding: chunked and Content-Length.
        let both =
            b"POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\nContent-Length: 1\r\n\r\n0\r\n\r\n";
        assert!(parse_http_request(&mut Cursor::new(&both[..]), &mut Vec::new()).is_err());

        // Interior bare CR in header line.
        let bare_cr = b"GET /x HTTP/1.1\r\nX-Foo: a\rb\r\n\r\n";
        assert!(parse_http_request(&mut Cursor::new(&bare_cr[..]), &mut Vec::new()).is_err());

        // Chunked size overflow / exceeding cap.
        let huge_chunk = b"ffffffffffffffff\r\n";
        assert!(read_chunked_body(&mut Cursor::new(&huge_chunk[..]), MAX_PROXY_BODY).is_err());

        // Excessive trailer headers.
        let mut trailers = String::from("0\r\n");
        for i in 0..=(MAX_HEADERS + 1) {
            trailers.push_str(&format!("X-T{i}: v\r\n"));
        }
        trailers.push_str("\r\n");
        assert!(read_chunked_body(&mut Cursor::new(trailers.as_bytes()), MAX_PROXY_BODY).is_err());
    }

    #[test]
    fn parse_request_supports_chunked_100_continue_and_absolute_target() {
        let raw = concat!(
            "POST http://example.local/items?a=1 HTTP/1.1\r\n",
            "Host: example.local\r\n",
            "Expect: 100-continue\r\n",
            "Content-Type: application/json; charset=utf-8\r\n",
            "X-Custom: ok\r\n",
            "User-Agent: test-agent\r\n",
            "Transfer-Encoding: chunked\r\n",
            "\r\n",
            "7\r\n",
            "{\"k\": 1\r\n",
            "1\r\n",
            "}\r\n",
            "0\r\n",
            "\r\n",
        );
        let mut reader = Cursor::new(raw.as_bytes());
        let mut client_out = Vec::new();
        let req = parse_http_request(&mut reader, &mut client_out)
            .unwrap()
            .unwrap();
        assert_eq!(
            String::from_utf8(client_out).unwrap(),
            "HTTP/1.1 100 Continue\r\n\r\n"
        );
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/items?a=1");
        assert_eq!(req.body, br#"{"k": 1}"#);

        let step = request_to_step(&req);
        let scenario_json = build_single_scenario(step, &["result".into()]);
        let parsed = Scenario::from_body(scenario_json.clone()).unwrap();
        assert!(parsed.scenario_id.starts_with("sha256:"));
        // Verify noise headers were dropped and JSON body was encoded with $map.
        let encoded = canonical_line(&scenario_json).unwrap();
        assert!(encoded.contains("\"x-custom\""));
        assert!(!encoded.contains("\"user-agent\""));
        assert!(!encoded.contains("\"expect\""));
        assert!(encoded.contains("\"$map\":[[\"k\",1]]"));
    }

    #[test]
    fn sequence_scenario_combines_steps_and_validates() {
        let s0 = request_to_step(&CapturedRequest {
            method: "POST".into(),
            path: "/items".into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: br#"{"name":"a"}"#.to_vec(),
        });
        let s1 = request_to_step(&CapturedRequest {
            method: "GET".into(),
            path: "/items".into(),
            headers: Vec::new(),
            body: Vec::new(),
        });
        let body = build_sequence_scenario(&[s0, s1], &["result".into(), "changed_files".into()]);
        let scenario = Scenario::from_body(body.clone()).unwrap();
        assert!(scenario.scenario_id.starts_with("sha256:"));
        assert_eq!(body["points"]["s0"]["after_step"], 0);
        assert_eq!(body["points"]["s0"]["components"], json!(["result"]));
        assert_eq!(body["points"]["done"]["after_step"], 1);
        assert_eq!(
            body["points"]["done"]["components"],
            json!(["result", "changed_files"])
        );
    }

    #[test]
    fn proxy_forwards_requests_and_captures_deduplicated_scenarios() {
        // Start a tiny mock upstream server on an ephemeral loopback port.
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let upstream_thread = thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = upstream.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut sink_out = Vec::new();
                let req = parse_http_request(&mut reader, &mut sink_out)
                    .unwrap()
                    .unwrap();
                let resp_body = format!("echo:{}:{}", req.method, req.path);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let proxy_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        let sink = Arc::new(CaptureSink::new(None).unwrap());
        let seq_steps = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_proxy_loop(
            proxy_listener,
            "127.0.0.1".into(),
            upstream_port,
            vec!["result".into()],
            false,
            Arc::clone(&sink),
            Arc::clone(&seq_steps),
            Arc::clone(&stop),
        );

        let send = |req_bytes: &[u8]| -> String {
            let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).unwrap();
            client.write_all(req_bytes).unwrap();
            let mut out = String::new();
            client.read_to_string(&mut out).unwrap();
            out
        };

        let r1 = send(b"GET /hello HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r1.contains("echo:GET:/hello"), "{r1}");
        let r2 = send(b"GET /hello HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r2.contains("echo:GET:/hello"), "{r2}");
        let r3 = send(b"GET /world HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r3.contains("echo:GET:/world"), "{r3}");

        stop_proxy(&stop, proxy_port);
        handle.join().unwrap();
        upstream_thread.join().unwrap();

        let sink = Arc::try_unwrap(sink).unwrap_or_else(|_| unreachable!());
        let outcome = sink.finish(None).unwrap();
        assert_eq!(outcome.total, 3);
        assert_eq!(outcome.lines.len(), 2);
    }
}
