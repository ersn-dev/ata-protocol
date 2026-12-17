//! The app process lifecycle and the HTTP/1.1 client that talks to it.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use ata_host::ProcessTree;

use super::ScenarioFailure;

const MAX_PORT_LINE: usize = 256;

pub(super) struct HttpResponse {
    pub(super) status: u16,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

pub(super) struct App {
    tree: ProcessTree,
    port: u16,
    timeout: Duration,
    stdout_thread: Option<thread::JoinHandle<()>>,
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
    }
}

impl App {
    pub(super) fn start(
        argv: &[OsString],
        cwd: &Path,
        timeout: Duration,
    ) -> Result<Self, ScenarioFailure> {
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut tree = ProcessTree::spawn(&mut command)
            .map_err(|err| ScenarioFailure::new(format!("cannot start app: {err}")))?;
        let stdout = tree
            .stdout
            .take()
            .ok_or_else(|| ScenarioFailure::new("cannot capture app stdout"))?;

        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let stdout_thread = thread::spawn(move || {
            read_app_stdout(stdout, tx, io::stderr());
        });

        let line = match rx.recv_timeout(timeout) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => {
                let _ = tree.terminate();
                let _ = stdout_thread.join();
                return Err(ScenarioFailure::new(format!(
                    "app did not report its port within {} s",
                    format_timeout(timeout)
                )));
            }
            Err(RecvTimeoutError::Disconnected) => Vec::new(),
        };

        let Some(port) = parse_port_line(&line) else {
            let _ = tree.terminate();
            let _ = stdout_thread.join();
            return Err(ScenarioFailure::new(format!(
                "app did not report its port: {:?}",
                String::from_utf8_lossy(&line)
            )));
        };

        Ok(Self {
            tree,
            port,
            timeout,
            stdout_thread: Some(stdout_thread),
        })
    }

    pub(super) fn stop(&mut self) {
        let _ = self.tree.terminate();
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
    }

    pub(super) fn request(
        &self,
        method: &str,
        path: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<HttpResponse, ScenarioFailure> {
        let deadline = Instant::now() + self.timeout;
        let timeout_err =
            || ScenarioFailure::new(format!("{method} {path}: HTTP request deadline exceeded"));
        let remaining = || -> Result<Duration, ScenarioFailure> {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                Err(timeout_err())
            } else {
                Ok(rem)
            }
        };

        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream = TcpStream::connect_timeout(&addr, remaining()?).map_err(|err| {
            if Instant::now() >= deadline || is_timeout(&err) {
                timeout_err()
            } else {
                ScenarioFailure::new(format!("{method} {path}: {err}"))
            }
        })?;
        let _ = stream.set_nodelay(true);

        // Build HTTP/1.1 request bytes.
        let mut req_buf = Vec::new();
        let _ = write!(req_buf, "{method} {path} HTTP/1.1\r\n");
        if !headers.contains_key("host") {
            let _ = write!(req_buf, "host: 127.0.0.1:{}\r\n", self.port);
        }
        if !headers.contains_key("connection") {
            req_buf.extend_from_slice(b"connection: close\r\n");
        }
        if let Some(bytes) = body
            && !headers.contains_key("content-length")
        {
            let _ = write!(req_buf, "content-length: {}\r\n", bytes.len());
        }
        for (k, v) in headers {
            let _ = write!(req_buf, "{k}: {v}\r\n");
        }
        req_buf.extend_from_slice(b"\r\n");
        if let Some(bytes) = body {
            req_buf.extend_from_slice(bytes);
        }

        // Write request with deadline.
        let mut written = 0;
        while written < req_buf.len() {
            stream
                .set_write_timeout(Some(remaining()?))
                .map_err(|err| ScenarioFailure::new(format!("{method} {path}: {err}")))?;
            match stream.write(&req_buf[written..]) {
                Ok(0) => {
                    return Err(ScenarioFailure::new(format!(
                        "{method} {path}: connection closed while sending request"
                    )));
                }
                Ok(n) => written += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(if Instant::now() >= deadline || is_timeout(&err) {
                        timeout_err()
                    } else {
                        ScenarioFailure::new(format!("{method} {path}: {err}"))
                    });
                }
            }
        }

        let mut reader = BufReader::new(DeadlineReader { stream, deadline });
        read_http_response(&mut reader, method, path, deadline)
    }
}

pub(super) fn read_app_stdout(
    mut stdout: impl Read,
    first_tx: mpsc::SyncSender<Vec<u8>>,
    mut diagnostics: impl Write,
) {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while line.len() < MAX_PORT_LINE {
        match stdout.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                line.clear();
                break;
            }
        }
    }
    let ended_with_lf = line.ends_with(b"\n");
    let _ = first_tx.send(line);
    if ended_with_lf {
        let mut buf = [0u8; 8192];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = diagnostics.write_all(&buf[..n]);
                    let _ = diagnostics.flush();
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
}

pub(super) fn parse_port_line(line: &[u8]) -> Option<u16> {
    if !line.ends_with(b"\n") {
        return None;
    }
    let trimmed = std::str::from_utf8(line).ok()?.trim();
    if !(1..=5).contains(&trimmed.len()) || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = trimmed.parse().ok()?;
    (port > 0).then_some(port)
}

fn format_timeout(timeout: Duration) -> String {
    let secs = timeout.as_secs_f64();
    if (secs.fract()).abs() < f64::EPSILON {
        format!("{}", secs as u64)
    } else {
        format!("{secs}")
    }
}

struct DeadlineReader {
    stream: TcpStream,
    deadline: Instant,
}

impl Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP request deadline exceeded",
            ));
        }
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(buf)
    }
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn map_http_io(err: io::Error, method: &str, path: &str, deadline: Instant) -> ScenarioFailure {
    if Instant::now() >= deadline || is_timeout(&err) {
        ScenarioFailure::new(format!("{method} {path}: HTTP request deadline exceeded"))
    } else {
        ScenarioFailure::new(format!("{method} {path}: {err}"))
    }
}

fn read_http_line(
    reader: &mut BufReader<DeadlineReader>,
    method: &str,
    path: &str,
    deadline: Instant,
) -> Result<Option<String>, ScenarioFailure> {
    let mut buf = Vec::new();
    let n = reader
        .read_until(b'\n', &mut buf)
        .map_err(|err| map_http_io(err, method, path, deadline))?;
    if n == 0 {
        return Ok(None);
    }
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|err| ScenarioFailure::new(format!("{method} {path}: invalid HTTP header: {err}")))
}

fn read_http_response(
    reader: &mut BufReader<DeadlineReader>,
    method: &str,
    path: &str,
    deadline: Instant,
) -> Result<HttpResponse, ScenarioFailure> {
    let (status, headers) = loop {
        let Some(status_line) = read_http_line(reader, method, path, deadline)? else {
            return Err(ScenarioFailure::new(format!(
                "{method} {path}: RemoteDisconnected: connection closed without response"
            )));
        };
        let mut parts = status_line.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        let code_str = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/1.") {
            return Err(ScenarioFailure::new(format!(
                "{method} {path}: BadStatusLine: {status_line:?}"
            )));
        }
        let status: u16 = code_str.parse().map_err(|_| {
            ScenarioFailure::new(format!("{method} {path}: BadStatusLine: {status_line:?}"))
        })?;
        let mut headers = Vec::new();
        loop {
            let Some(line) = read_http_line(reader, method, path, deadline)? else {
                return Err(ScenarioFailure::new(format!(
                    "{method} {path}: connection closed in headers"
                )));
            };
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        // Skip 1xx interim responses (e.g. 100 Continue).
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        break (status, headers);
    };

    let raw = if method == "HEAD" || matches!(status, 204 | 304) || (100..200).contains(&status) {
        Vec::new()
    } else if is_chunked(&headers) {
        read_chunked_body(reader, method, path, deadline)?
    } else if let Some(len) = content_length(&headers, method, path)? {
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|err| map_http_io(err, method, path, deadline))?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .read_to_end(&mut buf)
            .map_err(|err| map_http_io(err, method, path, deadline))?;
        buf
    };

    if Instant::now() >= deadline {
        return Err(ScenarioFailure::new(format!(
            "{method} {path}: HTTP request deadline exceeded"
        )));
    }
    Ok(HttpResponse {
        status,
        headers,
        body: raw,
    })
}

fn is_chunked(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| {
        k == "transfer-encoding"
            && v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
    })
}

fn content_length(
    headers: &[(String, String)],
    method: &str,
    path: &str,
) -> Result<Option<usize>, ScenarioFailure> {
    let mut found = None;
    for (k, v) in headers {
        if k == "content-length" {
            let parsed = v.trim().parse::<usize>().map_err(|_| {
                ScenarioFailure::new(format!("{method} {path}: invalid content-length {v:?}"))
            })?;
            found = Some(parsed);
        }
    }
    Ok(found)
}

fn read_chunked_body(
    reader: &mut BufReader<DeadlineReader>,
    method: &str,
    path: &str,
    deadline: Instant,
) -> Result<Vec<u8>, ScenarioFailure> {
    let mut out = Vec::new();
    loop {
        let Some(size_line) = read_http_line(reader, method, path, deadline)? else {
            return Err(ScenarioFailure::new(format!(
                "{method} {path}: IncompleteRead in chunked body"
            )));
        };
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16).map_err(|_| {
            ScenarioFailure::new(format!("{method} {path}: invalid chunk size {size_line:?}"))
        })?;
        if size == 0 {
            // Drain trailer lines until empty line.
            while let Some(trailer) = read_http_line(reader, method, path, deadline)? {
                if trailer.is_empty() {
                    break;
                }
            }
            return Ok(out);
        }
        let start = out.len();
        out.resize(start + size, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|err| map_http_io(err, method, path, deadline))?;
        // Consume trailing CRLF after chunk payload.
        let _ = read_http_line(reader, method, path, deadline)?;
    }
}
