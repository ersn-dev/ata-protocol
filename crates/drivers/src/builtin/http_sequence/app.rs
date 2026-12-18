//! The app process of one `http-sequence` scenario: launch, readiness (the port line on
//! stdout), forwarding of later stdout as diagnostics, and teardown.

use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use ata_host::ProcessTree;

use super::ScenarioFailure;

const MAX_PORT_LINE: usize = 256;

pub(super) struct App {
    tree: ProcessTree,
    pub(super) port: u16,
    pub(super) timeout: Duration,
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
}

fn read_app_stdout(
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

fn parse_port_line(line: &[u8]) -> Option<u16> {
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

#[cfg(test)]
mod tests {
    use std::{io::Cursor, time::Instant};

    use super::*;

    #[test]
    fn silent_and_partial_port_apps_time_out_and_are_reaped() {
        let root = tempfile::tempdir().unwrap();
        for setup in ["", "print(12345, end='', flush=True)"] {
            let code = format!("{setup}\nimport time; time.sleep(4)");
            let argv = vec![
                OsString::from("python3"),
                OsString::from("-c"),
                OsString::from(code),
            ];
            let started = Instant::now();
            let err = App::start(&argv, root.path(), Duration::from_millis(200))
                .err()
                .expect("expected startup timeout");
            assert!(
                err.0.contains("did not report its port within"),
                "{}",
                err.0
            );
            assert!(started.elapsed() < Duration::from_secs(3));
        }
    }

    #[test]
    fn read_app_stdout_forwards_post_ready_diagnostics() {
        let input = b"12345\napp diagnostic";
        let (tx, rx) = mpsc::sync_channel(1);
        let mut diag = Vec::new();
        read_app_stdout(Cursor::new(input), tx, &mut diag);
        let line = rx.recv().unwrap();
        assert_eq!(parse_port_line(&line), Some(12345));
        assert_eq!(diag, b"app diagnostic");
    }
}
