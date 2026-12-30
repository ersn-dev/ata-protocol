//! CLI shim capture (`ATA_RECORD_CMD` / safe `PATH` shim) and hidden `ata _record-exec`.

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, IsTerminal, Read, Seek, SeekFrom, Write},
    path::{MAIN_SEPARATOR, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use ata_host::{ProcessTree, store::entropy};
use ata_runtime::add::RecordTarget;
use ata_types::{
    api::ApiError,
    json::{
        canonical_json, parse_strict,
        serde_json::{Map, Value as Json, json},
    },
};

use super::{CaptureOutcome, CaptureSink, MAX_CAPTURE, encode_bytes_or_text, wait_process_tree};
use crate::invalid_request;

const ENV_TARGET: &str = "ATA_RECORD_TARGET";
const ENV_LOG: &str = "ATA_RECORD_LOG";
const ENV_ORIG_PATH: &str = "ATA_RECORD_ORIG_PATH";
const ENV_BASE_ENV: &str = "ATA_RECORD_BASE_ENV";
const ENV_ROOT: &str = "ATA_RECORD_ROOT";
const ENV_CMD: &str = "ATA_RECORD_CMD";

/// Environment variables ignored when computing per-call env diffs in `_record-exec`.
const IGNORED_ENV_KEYS: [&str; 12] = [
    "PATH",
    "HOME",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "TMPDIR",
    "TEMP",
    "TMP",
    "PATHEXT",
    "COMSPEC",
    "SYSTEMROOT",
];

/// Shell metacharacters refused unquoted when splitting the saved `--old` command line.
const SHELL_CHARS: [char; 7] = ['|', '&', ';', '<', '>', '$', '`'];

/// Private temporary directory removed on drop.
struct TempRecordDir {
    path: PathBuf,
}

impl TempRecordDir {
    fn create() -> Result<Self, ApiError> {
        let mut raw = [0u8; 16];
        entropy(&mut raw)?;
        let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let path = env::temp_dir().join(format!("ata-record-{hex}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|err| {
                    invalid_request(&format!("cannot create temp dir {}: {err}", path.display()))
                })?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&path).map_err(|err| {
                invalid_request(&format!("cannot create temp dir {}: {err}", path.display()))
            })?;
        }
        Ok(Self { path })
    }
}

impl Drop for TempRecordDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Run a CLI capture session by shimming the saved `--old` command.
pub(crate) fn capture(
    target: &RecordTarget,
    command: &[String],
    incremental_out: Option<&Path>,
) -> Result<CaptureOutcome, ApiError> {
    let old_line = target.old_command.as_deref().ok_or_else(|| {
        invalid_request("missing saved --old command for generated CLI migration")
    })?;
    let mut old_words = split_command(old_line)?;
    if old_words.is_empty() {
        return Err(invalid_request("saved --old command is empty"));
    }
    // Resolve a relative path with a directory separator against the project root so the shim
    // works regardless of the client command's working directory.
    if has_path_separator(&old_words[0]) && !Path::new(&old_words[0]).is_absolute() {
        old_words[0] = target
            .root
            .join(&old_words[0])
            .to_string_lossy()
            .into_owned();
    }

    let temp = TempRecordDir::create()?;
    let log_path = temp.path.join("captured.jsonl");
    let base_env_path = temp.path.join("base_env.json");
    write_base_env(&base_env_path)?;

    let ata_exe = env::current_exe()
        .map_err(|err| invalid_request(&format!("cannot locate current ata executable: {err}")))?;
    let shim_path = write_shim(&temp.path, "ata-record-cmd", &ata_exe)?;

    let orig_path = env::var_os("PATH");
    let bin_dir = maybe_write_basename_shim(&temp.path, &old_words, command, &ata_exe)?;
    let effective_path = match (&bin_dir, &orig_path) {
        (Some(dir), Some(existing)) => {
            let mut entries = vec![dir.clone()];
            entries.extend(env::split_paths(existing));
            Some(env::join_paths(entries).map_err(|err| {
                invalid_request(&format!("cannot construct PATH with shim dir: {err}"))
            })?)
        }
        (Some(dir), None) => Some(dir.as_os_str().to_owned()),
        (None, _) => None,
    };

    let target_json = canonical_json(&json!(old_words))
        .map_err(|err| invalid_request(&format!("cannot encode target command: {err}")))?;

    let sink = Arc::new(CaptureSink::new(incremental_out)?);
    let stop_tail = Arc::new(AtomicBool::new(false));
    let tail_offset = Arc::new(Mutex::new(0u64));
    let tail_handle = if incremental_out.is_some() {
        let log_clone = log_path.clone();
        let sink_clone = Arc::clone(&sink);
        let stop_clone = Arc::clone(&stop_tail);
        let offset_clone = Arc::clone(&tail_offset);
        Some(thread::spawn(move || {
            while !stop_clone.load(Ordering::Acquire) {
                if let Err(err) = drain_log(&log_clone, &sink_clone, &offset_clone) {
                    sink_clone.record_error(err);
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }))
    } else {
        None
    };

    let command_result: Result<Option<std::process::ExitStatus>, ApiError> = if !command.is_empty()
    {
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .env(ENV_CMD, &shim_path)
            .env(ENV_LOG, &log_path)
            .env(ENV_TARGET, &target_json)
            .env(ENV_ROOT, &target.root)
            .env(ENV_BASE_ENV, &base_env_path)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        if let Some(orig) = &orig_path {
            cmd.env(ENV_ORIG_PATH, orig);
        }
        if let Some(new_path) = &effective_path {
            cmd.env("PATH", new_path);
        }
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
        let _ = writeln!(io::stderr(), "ATA_RECORD_CMD={}", shim_path.display());
        let _ = writeln!(io::stderr(), "ATA_RECORD_LOG={}", log_path.display());
        let _ = writeln!(io::stderr(), "ATA_RECORD_TARGET={target_json}");
        let _ = writeln!(
            io::stderr(),
            "ATA_RECORD_BASE_ENV={}",
            base_env_path.display()
        );
        if let Some(orig) = &orig_path {
            let _ = writeln!(
                io::stderr(),
                "ATA_RECORD_ORIG_PATH={}",
                orig.to_string_lossy()
            );
        }
        if let Some(dir) = &bin_dir {
            let _ = writeln!(io::stderr(), "PATH_SHIM_DIR={}", dir.display());
        }
        let _ = writeln!(
            io::stderr(),
            "Recording CLI calls (Press Enter or close stdin to stop)"
        );
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
        Ok(None)
    };

    stop_tail.store(true, Ordering::Release);
    if let Some(handle) = tail_handle {
        let _ = handle.join();
    }
    let command_status = command_result?;
    drain_log(&log_path, &sink, &tail_offset)?;

    let sink =
        Arc::try_unwrap(sink).unwrap_or_else(|_| unreachable!("tail thread joined before unwrap"));
    sink.finish(command_status)
}

/// Hidden internal shim entry point (`ata _record-exec <args...>`).
///
/// Invokes the target command from `ATA_RECORD_TARGET`, tees stdin (up to 4 MiB), appends a
/// `ProgramInput` JSONL line to `ATA_RECORD_LOG`, and returns the child's exit code.
pub(crate) fn exec_shim() -> i32 {
    match exec_shim_inner() {
        Ok(code) => code,
        Err(msg) => {
            let _ = writeln!(io::stderr(), "ata _record-exec: {msg}");
            2
        }
    }
}

fn exec_shim_inner() -> Result<i32, String> {
    let target_raw = env::var(ENV_TARGET).map_err(|_| format!("missing {ENV_TARGET}"))?;
    let target_json =
        parse_strict(&target_raw).map_err(|err| format!("invalid {ENV_TARGET}: {err}"))?;
    let target_arr = target_json
        .as_array()
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| format!("{ENV_TARGET} must be a non-empty JSON array"))?;
    let mut target_words = Vec::with_capacity(target_arr.len());
    for item in target_arr {
        let word = item
            .as_str()
            .ok_or_else(|| format!("{ENV_TARGET} elements must be strings"))?;
        target_words.push(word.to_owned());
    }

    let log_path = env::var_os(ENV_LOG)
        .map(PathBuf::from)
        .ok_or_else(|| format!("missing {ENV_LOG}"))?;
    let orig_path = env::var_os(ENV_ORIG_PATH);
    let base_env = env::var_os(ENV_BASE_ENV)
        .map(PathBuf::from)
        .and_then(|p| read_base_env(&p).ok())
        .unwrap_or_default();

    let forwarded_os: Vec<OsString> = env::args_os().skip(2).collect();
    let forwarded_strings: Vec<String> = forwarded_os
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    let current_env: BTreeMap<String, String> = env::vars().collect();
    let env_diff = compute_env_diff(&base_env, &current_env);

    let mut cmd = Command::new(&target_words[0]);
    cmd.args(&target_words[1..]).args(&forwarded_os);

    if let Some(path) = orig_path {
        cmd.env("PATH", path);
    } else {
        cmd.env_remove("PATH");
    }
    for (k, _) in env::vars_os() {
        if k.to_string_lossy().starts_with("ATA_RECORD_") {
            cmd.env_remove(&k);
        }
    }

    let stdin_is_tty = io::stdin().is_terminal();
    if stdin_is_tty {
        cmd.stdin(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn {:?}: {err}", target_words[0]))?;

    let captured_stdin = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdin_done = if let Some(mut child_stdin) = child.stdin.take() {
        let buf = Arc::clone(&captured_stdin);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut parent_stdin = io::stdin().lock();
            let mut chunk = [0u8; 8192];
            loop {
                match parent_stdin.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let slice = &chunk[..n];
                        {
                            let mut guard = buf
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let remaining = MAX_CAPTURE.saturating_sub(guard.len());
                            if remaining > 0 {
                                guard.extend_from_slice(&slice[..n.min(remaining)]);
                            }
                        }
                        if child_stdin.write_all(slice).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = child_stdin.flush();
            drop(child_stdin);
            let _ = tx.send(());
        });
        Some(rx)
    } else {
        None
    };

    let status = child
        .wait()
        .map_err(|err| format!("failed waiting for child: {err}"))?;

    if let Some(rx) = stdin_done {
        let _ = rx.recv_timeout(Duration::from_millis(200));
    }

    let stdin_bytes = captured_stdin
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let record_line = format_program_input(&forwarded_strings, &stdin_bytes, &env_diff)?;
    append_locked_line(&log_path, &record_line)?;

    Ok(status.code().unwrap_or(1))
}

/// Format one `ProgramInput` JSONL line (omitting empty `stdin` and empty `env`).
pub(crate) fn format_program_input(
    args: &[String],
    stdin: &[u8],
    env_diff: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut map = Map::new();
    map.insert("args".to_owned(), json!(args));
    if !stdin.is_empty() {
        map.insert("stdin".to_owned(), encode_bytes_or_text(stdin));
    }
    if !env_diff.is_empty() {
        let env_map: Map<String, Json> = env_diff
            .iter()
            .map(|(k, v)| (k.clone(), Json::String(v.clone())))
            .collect();
        map.insert("env".to_owned(), Json::Object(env_map));
    }
    canonical_json(&Json::Object(map)).map_err(|err| format!("cannot encode input line: {err}"))
}

/// Compute added or modified UTF-8 environment variables, ignoring noisy/internal keys.
pub(crate) fn compute_env_diff(
    base: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut diff = BTreeMap::new();
    for (k, v) in current {
        if is_ignored_env_key(k) {
            continue;
        }
        if base.get(k) != Some(v) {
            diff.insert(k.clone(), v.clone());
        }
    }
    diff
}

fn is_ignored_env_key(key: &str) -> bool {
    key.starts_with("ATA_RECORD_")
        || IGNORED_ENV_KEYS
            .iter()
            .any(|ignored| key.eq_ignore_ascii_case(ignored))
}

fn append_locked_line(path: &Path, line: &str) -> Result<(), String> {
    // Windows locks only a handle opened with read access.
    let mut file = OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    file.lock()
        .map_err(|err| format!("cannot lock {}: {err}", path.display()))?;
    writeln!(file, "{line}")
        .and_then(|()| file.flush())
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

fn drain_log(log_path: &Path, sink: &CaptureSink, offset: &Mutex<u64>) -> Result<(), ApiError> {
    let Ok(mut file) = File::open(log_path) else {
        return Ok(());
    };
    let mut pos = offset
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    file.seek(SeekFrom::Start(*pos))
        .map_err(|err| invalid_request(&format!("cannot seek capture log: {err}")))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|err| invalid_request(&format!("cannot read capture log: {err}")))?;
        if read == 0 {
            break;
        }
        if !line.ends_with('\n') {
            // Partial line still being written; retry on next poll.
            break;
        }
        *pos += read as u64;
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            sink.push_line(trimmed.to_owned())?;
        }
    }
    Ok(())
}

fn write_base_env(path: &Path) -> Result<(), ApiError> {
    let map: Map<String, Json> = env::vars().map(|(k, v)| (k, Json::String(v))).collect();
    let text = canonical_json(&Json::Object(map))
        .map_err(|err| invalid_request(&format!("cannot serialize base env: {err}")))?;
    fs::write(path, text)
        .map_err(|err| invalid_request(&format!("cannot write {}: {err}", path.display())))
}

fn read_base_env(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let text = fs::read_to_string(path).map_err(|err| err.to_string())?;
    let json = parse_strict(&text).map_err(|err| err.to_string())?;
    let obj = json.as_object().ok_or("base env is not an object")?;
    let mut map = BTreeMap::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            map.insert(k.clone(), s.to_owned());
        }
    }
    Ok(map)
}

fn write_shim(dir: &Path, name: &str, ata_exe: &Path) -> Result<PathBuf, ApiError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        let escaped = ata_exe.to_string_lossy().replace('\'', r"'\''");
        let script = format!("#!/bin/sh\nexec '{escaped}' _record-exec \"$@\"\n");
        fs::write(&path, script).map_err(|err| {
            invalid_request(&format!("cannot write shim {}: {err}", path.display()))
        })?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|err| {
            invalid_request(&format!("cannot chmod shim {}: {err}", path.display()))
        })?;
        Ok(path)
    }
    #[cfg(windows)]
    {
        let filename = if name.to_ascii_lowercase().ends_with(".cmd") {
            name.to_owned()
        } else {
            format!("{name}.cmd")
        };
        let path = dir.join(filename);
        let script = format_windows_cmd_shim(ata_exe);
        fs::write(&path, script).map_err(|err| {
            invalid_request(&format!("cannot write shim {}: {err}", path.display()))
        })?;
        Ok(path)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn format_windows_cmd_shim(ata_exe: &Path) -> String {
    let escaped = ata_exe.to_string_lossy().replace('%', "%%");
    format!("@\"{escaped}\" _record-exec %*\r\n")
}

/// Only create a `PATH` basename shim when `old_words` is a single executable and its basename
/// does not collide with the client command's own executable basename.
fn maybe_write_basename_shim(
    temp_dir: &Path,
    old_words: &[String],
    command: &[String],
    ata_exe: &Path,
) -> Result<Option<PathBuf>, ApiError> {
    if !should_create_basename_shim(old_words, command) {
        return Ok(None);
    }
    let Some(base) = Path::new(&old_words[0])
        .file_name()
        .and_then(|s| s.to_str())
    else {
        return Ok(None);
    };
    let bin_dir = temp_dir.join("bin");
    fs::create_dir_all(&bin_dir)
        .map_err(|err| invalid_request(&format!("cannot create {}: {err}", bin_dir.display())))?;
    #[cfg(windows)]
    let shim_name = Path::new(base)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(base);
    #[cfg(unix)]
    let shim_name = base;
    write_shim(&bin_dir, shim_name, ata_exe)?;
    Ok(Some(bin_dir))
}

/// Whether it is safe to expose a `PATH` basename shim for `old_words`.
pub(crate) fn should_create_basename_shim(old_words: &[String], command: &[String]) -> bool {
    if old_words.len() != 1 {
        return false;
    }
    let old_path = Path::new(&old_words[0]);
    let Some(old_base) = old_path.file_name() else {
        return false;
    };
    if old_base.is_empty() || old_base == "." || old_base == ".." {
        return false;
    }
    if let Some(cmd0) = command.first()
        && command_names_collide(old_path, Path::new(cmd0))
    {
        return false;
    }
    true
}

fn command_names_collide(old_path: &Path, cmd_path: &Path) -> bool {
    #[cfg(windows)]
    {
        if stem_collides_case_insensitive(old_path, cmd_path) {
            return true;
        }
    }
    old_path.file_name() == cmd_path.file_name()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn stem_collides_case_insensitive(a: &Path, b: &Path) -> bool {
    match (
        a.file_stem().and_then(|s| s.to_str()),
        b.file_stem().and_then(|s| s.to_str()),
    ) {
        (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
        _ => false,
    }
}

fn has_path_separator(word: &str) -> bool {
    word.contains('/') || word.contains(MAIN_SEPARATOR)
}

/// Split a command line at whitespace while preserving single/double-quoted segments.
/// Mirrors `ata_runtime::diff::input::split`.
pub(crate) fn split_command(line: &str) -> Result<Vec<String>, ApiError> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for ch in line.chars() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => word.get_or_insert_default().push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                word.get_or_insert_default();
            }
            None if ch.is_whitespace() => words.extend(word.take()),
            None if SHELL_CHARS.contains(&ch) => {
                return Err(invalid_request(&format!(
                    "{ch} needs a shell and commands run without one; quote it to pass it on"
                )));
            }
            None if ch == '\0' => return Err(invalid_request("the command contains NUL")),
            None => word.get_or_insert_default().push(ch),
        }
    }
    if let Some(open) = quote {
        return Err(invalid_request(&format!("the quote {open} is not closed")));
    }
    words.extend(word);
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_command_preserves_quotes_and_rejects_unquoted_shell_chars() {
        assert_eq!(
            split_command(r#"python3 "my dir/old.py" --flag 'a b'"#).unwrap(),
            vec!["python3", "my dir/old.py", "--flag", "a b"]
        );
        assert!(split_command("foo | bar").is_err());
        assert!(split_command("foo 'unclosed").is_err());
    }

    #[test]
    fn basename_shim_guard_skips_interpreters_and_colliding_commands() {
        assert!(should_create_basename_shim(
            &["./bin/calc".into()],
            &["pytest".into()]
        ));
        assert!(should_create_basename_shim(&["calc".into()], &[]));
        // Multi-word interpreter + script must NOT shim `python3` on PATH.
        assert!(!should_create_basename_shim(
            &["python3".into(), "old.py".into()],
            &["pytest".into()]
        ));
        // Same basename as the client command must NOT shadow the client itself.
        assert!(!should_create_basename_shim(
            &["./old/tool".into()],
            &["tool".into(), "test".into()]
        ));
        // Windows stem collision helper matches `.exe` case-insensitively.
        assert!(stem_collides_case_insensitive(
            Path::new("./old/tool.exe"),
            Path::new("TOOL")
        ));
        assert!(!stem_collides_case_insensitive(
            Path::new("./old/tool.exe"),
            Path::new("pytest")
        ));
    }

    #[test]
    fn windows_cmd_shim_escapes_percent_signs() {
        let shim = format_windows_cmd_shim(Path::new(r"C:\Users\a%TEMP%b\ata.exe"));
        assert_eq!(
            shim,
            "@\"C:\\Users\\a%%TEMP%%b\\ata.exe\" _record-exec %*\r\n"
        );
    }

    #[test]
    fn env_diff_keeps_added_and_modified_and_filters_noise() {
        let base = BTreeMap::from([
            ("KEEP".into(), "same".into()),
            ("CHANGE".into(), "old".into()),
            ("PATH".into(), "/usr/bin".into()),
        ]);
        let current = BTreeMap::from([
            ("KEEP".into(), "same".into()),
            ("CHANGE".into(), "new".into()),
            ("ADDED".into(), "1".into()),
            ("PATH".into(), "/tmp/bin:/usr/bin".into()),
            ("ATA_RECORD_LOG".into(), "/tmp/log".into()),
            ("SHLVL".into(), "2".into()),
            ("PWD".into(), "/tmp".into()),
        ]);
        let diff = compute_env_diff(&base, &current);
        assert_eq!(
            diff,
            BTreeMap::from([
                ("ADDED".into(), "1".into()),
                ("CHANGE".into(), "new".into())
            ])
        );
    }

    #[test]
    fn format_program_input_handles_utf8_and_binary_stdin() {
        let plain =
            format_program_input(&["--sum".into(), "1".into()], b"", &BTreeMap::new()).unwrap();
        assert_eq!(plain, r#"{"args":["--sum","1"]}"#);

        let text_stdin = format_program_input(
            &[],
            b"hello\n",
            &BTreeMap::from([("LANG".into(), "C".into())]),
        )
        .unwrap();
        assert_eq!(
            text_stdin,
            r#"{"args":[],"env":{"LANG":"C"},"stdin":"hello\n"}"#
        );

        let bin_stdin = format_program_input(&[], &[0xff, 0x00, 0xfe], &BTreeMap::new()).unwrap();
        assert!(bin_stdin.contains(r#""$bytes""#), "{bin_stdin}");
    }

    #[test]
    fn locked_append_and_drain_log_preserve_lines() {
        let temp = TempRecordDir::create().unwrap();
        let log = temp.path.join("captured.jsonl");
        append_locked_line(&log, r#"{"args":["a"]}"#).unwrap();
        append_locked_line(&log, r#"{"args":["a"]}"#).unwrap();
        append_locked_line(&log, r#"{"args":["b"]}"#).unwrap();

        let sink = CaptureSink::new(None).unwrap();
        let offset = Mutex::new(0u64);
        drain_log(&log, &sink, &offset).unwrap();
        let outcome = sink.finish(None).unwrap();
        assert_eq!(outcome.total, 3);
        assert_eq!(outcome.lines.len(), 2);
    }
}
