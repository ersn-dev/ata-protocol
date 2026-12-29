//! Subprocess lifecycle for every command ATA launches (tools, drivers, runners and checkers),
//! and the resolution of host commands: a command whose executable is exactly `ata` names the
//! ATA host itself (tool protocol §2.4); evidence binds its identity.
//!
//! On Unix the command starts in its own process group. Once the direct child exits, or when
//! the caller gives up on it, the whole group receives `SIGKILL` before the direct child is
//! reaped, so its PID keeps naming the group until then. A descendant that moved itself to
//! another process group or session is out of reach. When this process itself is killed or
//! crashes, a guard process kills the groups that it leaves behind.
//!
//! On Windows the command runs in a Job Object created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
//! (the child starts suspended until it is assigned); terminating the job kills every process
//! in it.

use std::{
    collections::{HashMap, HashSet},
    env,
    fs::{File, FileTimes, Metadata},
    io::{self, Read, Write as _},
    path::{Path, PathBuf},
    process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Mutex, PoisonError, RwLock,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use ata_types::json::{
    reader_digest,
    serde_json::{Value as Json, json},
};
use sysinfo::{
    MemoryRefreshKind, Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System,
};

/// A launched command together with every process it starts.
///
/// The tree is killed when the direct child exits ([`ProcessTree::try_finish`]), on
/// [`ProcessTree::terminate`], and on drop. Pipes requested on the command are moved into the
/// public fields at spawn.
pub struct ProcessTree {
    #[cfg(unix)]
    child: std::process::Child,
    #[cfg(windows)]
    child: Box<dyn process_wrap::std::ChildWrapper>,
    status: Option<ExitStatus>,
    /// The direct child's stdin, when piped.
    pub stdin: Option<ChildStdin>,
    /// The direct child's stdout, when piped.
    pub stdout: Option<ChildStdout>,
    /// The direct child's stderr, when piped.
    pub stderr: Option<ChildStderr>,
}

/// Default per-process-tree resident memory limit in MiB (`1024` MiB = 1 GiB).
///
/// A `memory_mb` setting of `0` disables the limit (for large architectures that need more RAM
/// than a fixed cap).
pub const DEFAULT_MEMORY_MB: u64 = 1024;

/// Maximum portable `memory_mb` value: the JSON safe integer ceiling (`2^53 - 1`, data-model §1.5).
pub const MAX_MEMORY_MB: u64 = 9_007_199_254_740_991;

/// Convert a `memory_mb` setting in MiB to a byte ceiling; `0` means no limit (`None`).
pub fn memory_bytes_of_mb(memory_mb: u64) -> Option<u64> {
    (memory_mb > 0).then(|| memory_mb.saturating_mul(1024 * 1024))
}

/// Total physical RAM of the host machine in bytes, or `None` if the OS does not report it.
pub fn total_memory_bytes() -> Option<u64> {
    let system = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()),
    );
    let total = system.total_memory();
    (total > 0).then_some(total)
}

/// Tracks resident memory (RSS / working set) of a spawned [`ProcessTree`] across Linux, macOS,
/// and Windows without inspecting virtual address space (which Go, Node.js/V8, and JVM reserve
/// in gigabytes at startup).
pub struct MemoryMonitor {
    system: System,
    root: SysPid,
}

impl MemoryMonitor {
    /// Start monitoring the process tree rooted at `pid`.
    pub fn new(pid: u32) -> Self {
        Self {
            system: System::new(),
            root: SysPid::from_u32(pid),
        }
    }

    /// Current resident memory in bytes. When `include_descendants` is `false`, refreshes only the
    /// root process; when `true`, sums the root and all live descendants.
    pub fn rss_bytes(&mut self, include_descendants: bool) -> u64 {
        let kind = ProcessRefreshKind::nothing().with_memory();
        if !include_descendants {
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[self.root]),
                true,
                kind,
            );
            return self
                .system
                .process(self.root)
                .map_or(0, |process| process.memory());
        }
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let mut children: HashMap<SysPid, Vec<SysPid>> = HashMap::new();
        for (&pid, process) in self.system.processes() {
            if let Some(parent) = process.parent() {
                children.entry(parent).or_default().push(pid);
            }
        }
        let mut visited = HashSet::new();
        let mut stack = vec![self.root];
        let mut total: u64 = 0;
        while let Some(pid) = stack.pop() {
            if !visited.insert(pid) {
                continue;
            }
            if let Some(process) = self.system.process(pid) {
                total = total.saturating_add(process.memory());
            }
            if let Some(descendants) = children.get(&pid) {
                stack.extend(descendants.iter().copied());
            }
        }
        total
    }
}

/// Variables the host removes from every child environment, so no child learns the local
/// authority location (state and trust).
pub const STRIPPED_ENV: [&str; 2] = ["ATA_AUTHORITY_DIR", "XDG_DATA_HOME"];

/// Held for writing while a process starts and for reading while [`copy_file`] has its copy open.
/// Until a new process has replaced itself with its program it holds every open file, and no
/// system runs a program that is still open for writing.
static STARTING: RwLock<()> = RwLock::new(());

/// How many bytes can still be written in the file system of `path`; `None` where that is unknown.
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let space = rustix::fs::statvfs(path).ok()?;
        Some(space.f_bavail.saturating_mul(space.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Copy a file with its permissions and modification time, into the file at `to` if there is
/// one. Unlike a copy made by other means,
/// it can be run at once, also while other threads start processes.
pub fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let metadata = source.metadata()?;
    let _open = STARTING.read().unwrap_or_else(PoisonError::into_inner);
    let mut copy = File::create(to)?;
    io::copy(&mut source, &mut copy)?;
    copy.set_times(FileTimes::new().set_modified(metadata.modified()?))?;
    copy.set_permissions(metadata.permissions())
}

/// Reads `+ <group>` for each process group that starts and `- <group>` for each that was killed.
/// Its input ends with the process that started it, however that ends, and what is left is killed.
#[cfg(unix)]
const GUARD: &str = r#"
live=
while read -r change group; do
    if [ "$change" = + ]; then
        live="$live $group"
    else
        rest=
        for one in $live; do
            [ "$one" = "$group" ] || rest="$rest $one"
        done
        live=$rest
    fi
done
for group in $live; do
    kill -s KILL -- "-$group"
done
"#;

/// Tell the guard of this process about a group; the first call starts it. A drop handler cannot
/// do its work, because nothing runs in a process that is killed. Without a guard, only that case
/// is not covered, so a system without `/bin/sh` is no error.
#[cfg(unix)]
fn tell_guard(change: char, group: u32) {
    use std::{os::unix::process::CommandExt as _, process::Child, sync::LazyLock};
    static RUNNING: LazyLock<Option<Mutex<Child>>> = LazyLock::new(|| {
        // Its own group, so that what kills this process does not reach it, and no pipe of this
        // process, which it would hold open.
        let guard = Command::new("/bin/sh")
            .args(["-c", GUARD])
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn();
        guard.ok().map(Mutex::new)
    });
    if let Some(guard) = &*RUNNING {
        let mut guard = guard.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stdin) = &mut guard.stdin {
            // One write, so that a line is never told in part.
            let _ = stdin.write_all(format!("{change} {group}\n").as_bytes());
        }
    }
}

impl ProcessTree {
    /// Spawn `command` as the root of a new process tree.
    ///
    /// Strips `ATA_AUTHORITY_DIR` and `XDG_DATA_HOME` from the child environment so spawned
    /// drivers, operations, and checkers do not inherit local authority locations.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        for name in STRIPPED_ENV {
            command.env_remove(name);
        }
        let _starting = STARTING.write().unwrap_or_else(PoisonError::into_inner);
        #[cfg(unix)]
        let (child, (stdin, stdout, stderr)) = {
            use std::os::unix::process::CommandExt as _;
            let mut child = command.process_group(0).spawn()?;
            #[cfg(target_os = "linux")]
            {
                // Best-effort safeguard: if the host runs out of memory before polling catches an
                // instant allocation spike, prefer killing the test child tree over the terminal.
                let _ = std::fs::write(format!("/proc/{}/oom_score_adj", child.id()), "1000");
            }
            tell_guard('+', child.id());
            let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
            (child, pipes)
        };
        #[cfg(windows)]
        let (child, (stdin, stdout, stderr)) = {
            use process_wrap::std::{CommandWrap, JobObject, KillOnDrop};
            // `KillOnDrop` first: it sets the job's kill-on-close limit and stays inside the job
            // wrapper, so `inner_mut` reaches the direct child alone.
            let mut wrap = CommandWrap::from(std::mem::replace(command, Command::new("")));
            wrap.wrap(KillOnDrop).wrap(JobObject);
            let child = wrap.spawn();
            *command = wrap.into_command();
            let mut child = child?;
            let pipes = (
                child.stdin().take(),
                child.stdout().take(),
                child.stderr().take(),
            );
            (child, pipes)
        };
        Ok(Self {
            child,
            status: None,
            stdin,
            stdout,
            stderr,
        })
    }

    /// OS process identifier of the direct child.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The direct child's exit status once it has exited. Its remaining tree is killed first,
    /// so pipes that descendants inherited reach end of file.
    pub fn try_finish(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }
        #[cfg(unix)]
        let exited = exited_unreaped(&self.child, rustix::process::WaitIdOptions::NOHANG)?;
        #[cfg(windows)]
        let exited = self.child.inner_mut().try_wait()?.is_some();
        if exited {
            self.terminate().map(Some)
        } else {
            Ok(None)
        }
    }

    /// Kill the whole tree and reap the direct child; idempotent.
    pub fn terminate(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        #[cfg(unix)]
        let (killed, status) = {
            use rustix::{
                io::Errno,
                process::{Pid, Signal, WaitIdOptions, kill_process_group},
            };
            let group = Pid::from_child(&self.child);
            let mut killed = kill_process_group(group, Signal::KILL);
            // The direct child may have left the group; it is still unreaped, so its PID is ours.
            let _ = self.child.kill();
            if killed == Err(Errno::PERM) {
                // Darwin skips members that are exiting or have exited and refuses the signal
                // when no other is left. An exiting child cannot be waited for yet, so wait
                // until it has exited, then signal whatever the group still holds. If that is
                // refused too, no member is left that this process may signal.
                exited_unreaped(&self.child, WaitIdOptions::empty())?;
                killed = match kill_process_group(group, Signal::KILL) {
                    Err(Errno::PERM) => Ok(()),
                    again => again,
                };
            }
            let killed = match killed {
                Ok(()) | Err(Errno::SRCH) => Ok(()),
                Err(error) => Err(io::Error::from(error)),
            };
            // Before the child is reaped: after that, its number can name another group.
            tell_guard('-', self.child.id());
            (killed, self.child.wait()?)
        };
        #[cfg(windows)]
        let (killed, status) = {
            let killed = self.child.start_kill();
            if killed.is_err() {
                let _ = self.child.inner_mut().kill();
            }
            (killed, self.child.wait()?)
        };
        self.status = Some(status);
        killed.map(|()| status)
    }
}

/// Whether the direct child has exited; waits for its exit unless `options` holds `NOHANG`.
/// `NOWAIT` leaves it unreaped, so its PID still names the group.
#[cfg(unix)]
fn exited_unreaped(
    child: &std::process::Child,
    options: rustix::process::WaitIdOptions,
) -> io::Result<bool> {
    use rustix::{
        io::retry_on_intr,
        process::{Pid, WaitId, WaitIdOptions, waitid},
    };
    let options = options | WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    let exited = retry_on_intr(|| waitid(WaitId::Pid(Pid::from_child(child)), options))?;
    Ok(exited.is_some())
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

/// One program run to its end, or stopped at its deadline or memory limit.
#[derive(Debug)]
pub enum ProgramRun {
    /// The program ended and its output was read to the end.
    Finished {
        /// How the program ended.
        status: ExitStatus,
        /// What it wrote to stdout.
        stdout: Capture,
        /// What it wrote to stderr.
        stderr: Capture,
    },
    /// The deadline passed before the program ended or its output closed.
    TimedOut,
    /// The process tree exceeded its configured resident memory ceiling.
    MemoryLimit,
}

/// The bytes read from one output stream, up to the caller's limit.
#[derive(Debug)]
pub struct Capture {
    /// The first bytes of the stream.
    pub bytes: Vec<u8>,
    /// Whether the stream held more than the limit.
    pub truncated: bool,
}

/// How often a running program is checked for its exit.
const POLL: Duration = Duration::from_millis(1);
/// How often the direct child's resident memory is sampled once a run passes the initial window.
const MEMORY_POLL: Duration = Duration::from_millis(25);
/// How often the full descendant tree's resident memory is sampled.
const TREE_MEMORY_POLL: Duration = Duration::from_millis(100);

/// The most of the stderr of a process that is kept for its error.
const MAX_STDERR_TAIL: usize = 4096;

/// Read a process's piped stderr to its end on its own thread, so that it cannot block, and
/// keep the last of it.
pub(crate) fn drain(pipe: Option<ChildStderr>) -> Option<Receiver<Vec<u8>>> {
    let mut pipe = pipe?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut tail = Vec::new();
        let mut chunk = [0; MAX_STDERR_TAIL];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    tail.extend_from_slice(&chunk[..read]);
                    tail.drain(..tail.len().saturating_sub(MAX_STDERR_TAIL));
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = sender.send(tail);
    });
    Some(receiver)
}

/// `error` with the end of what its process wrote to stderr. Only for a process that was given
/// no input that could be hidden, and only after it was stopped.
pub(crate) fn with_stderr(error: String, stderr: Option<&Receiver<Vec<u8>>>) -> String {
    // A descendant that left the process tree can hold the pipe open: do not wait for it.
    let tail = stderr.and_then(|tail| tail.recv_timeout(Duration::from_secs(1)).ok());
    match tail.as_deref().map(String::from_utf8_lossy) {
        Some(text) if !text.trim().is_empty() => {
            format!("{error}\nIt wrote to stderr:\n{}", text.trim())
        }
        _ => error,
    }
}

/// Run `command` once with `stdin`, keeping at most `limit` bytes of each output stream.
///
/// The whole process tree is killed when the program exits, at the deadline, or when its resident
/// memory exceeds `memory_limit` (when `Some`). A descendant that escaped the tree and holds an
/// output open cannot outlast the deadline either.
pub fn run_program(
    command: &mut Command,
    stdin: Vec<u8>,
    timeout: Duration,
    limit: usize,
    memory_limit: Option<u64>,
) -> io::Result<ProgramRun> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut tree = ProcessTree::spawn(command)?;
    // Starting may have to wait for a copy; that is not the program's time.
    let started = Instant::now();
    let deadline = started + timeout;
    if let Some(mut pipe) = tree.stdin.take() {
        thread::spawn(move || {
            // A program that exits without reading its input closes the pipe; that is its
            // behavior, not a failure of the run.
            let _ = pipe.write_all(&stdin);
        });
    }
    let stdout = capture(tree.stdout.take(), limit);
    let stderr = capture(tree.stderr.take(), limit);
    let mut monitor: Option<MemoryMonitor> = None;
    let mut next_self_check = started + MEMORY_POLL;
    let mut next_tree_check = started + TREE_MEMORY_POLL;
    let status = loop {
        if let Some(status) = tree.try_finish()? {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            tree.terminate()?;
            return Ok(ProgramRun::TimedOut);
        }
        if let Some(max_bytes) = memory_limit
            && now >= next_self_check
        {
            let monitor = monitor.get_or_insert_with(|| MemoryMonitor::new(tree.pid()));
            let include_descendants = now >= next_tree_check;
            let rss = monitor.rss_bytes(include_descendants);
            if rss > max_bytes {
                tree.terminate()?;
                return Ok(ProgramRun::MemoryLimit);
            }
            next_self_check = now + MEMORY_POLL;
            if include_descendants {
                next_tree_check = now + TREE_MEMORY_POLL;
            }
        }
        thread::sleep(POLL);
    };
    let (Some(stdout), Some(stderr)) = (received(&stdout, deadline)?, received(&stderr, deadline)?)
    else {
        return Ok(ProgramRun::TimedOut);
    };
    Ok(ProgramRun::Finished {
        status,
        stdout,
        stderr,
    })
}

/// Read a pipe to its end on its own thread, keeping at most `limit` bytes.
fn capture(
    pipe: Option<impl Read + Send + 'static>,
    limit: usize,
) -> Receiver<io::Result<Capture>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let read = || {
            let mut bytes = Vec::new();
            let Some(pipe) = pipe else {
                return Ok(Capture {
                    bytes,
                    truncated: false,
                });
            };
            let mut limited = pipe.take(limit as u64 + 1);
            limited.read_to_end(&mut bytes)?;
            let truncated = bytes.len() > limit;
            if truncated {
                bytes.truncate(limit);
                io::copy(&mut limited.into_inner(), &mut io::sink())?;
            }
            Ok(Capture { bytes, truncated })
        };
        let _ = sender.send(read());
    });
    receiver
}

/// The captured stream, or `None` when it is still open at the deadline. A program that has
/// just ended gets a moment for its last output to arrive.
fn received(
    capture: &Receiver<io::Result<Capture>>,
    deadline: Instant,
) -> io::Result<Option<Capture>> {
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(100));
    match capture.recv_timeout(wait) {
        Ok(result) => result.map(Some),
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("output reader panicked")),
    }
}

/// The exit code of an ended program: the POSIX status, or Windows' unsigned 32-bit exit code.
/// `None` when it ended without one (a POSIX signal).
pub fn exit_code(status: ExitStatus) -> Option<i64> {
    #[cfg(windows)]
    {
        status.code().map(|code| i64::from(code.cast_unsigned()))
    }
    #[cfg(not(windows))]
    {
        status.code().map(i64::from)
    }
}

/// Test helper: whether `pid` names a live (not zombie) process, polled briefly so a just-killed
/// process has time to disappear.
#[cfg(all(test, unix))]
pub(crate) fn dead_soon(pid: &str) -> bool {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let alive = || {
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        !stat.trim().is_empty() && !stat.trim().starts_with('Z')
    };
    let until = Instant::now() + Duration::from_secs(2);
    while alive() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    !alive()
}

/// The reserved executable name of a host command.
pub(crate) const NAME: &str = "ata";

/// The `ata` executable of the running host's installation: the one next to the running
/// executable (`ata` itself, or the `ata-mcp` installed beside it), never a `PATH` entry.
pub(crate) fn executable() -> Result<PathBuf, String> {
    let current = env::current_exe().map_err(|err| format!("host executable: {err}"))?;
    let directory = current
        .parent()
        .ok_or("host executable has no parent directory")?;
    Ok(directory.join(format!("{NAME}{}", env::consts::EXE_SUFFIX)))
}

/// File metadata that changes whenever the executable at a path is rewritten or replaced. The
/// creation time catches a replacement that keeps size and mtime (a copy on Windows preserves
/// the last write time), where no inode or ctime is available.
#[derive(PartialEq)]
struct Fingerprint {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

impl Fingerprint {
    fn of(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            inode: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
}

/// Executable digests already computed by this process. Every revision, evidence and checker
/// identity binds the host identity, so one command needs it many times; hashing the whole
/// executable each time dominated command wall time. An entry is reused only while the file's
/// fingerprint is unchanged, so replacing the executable mid-process is still detected.
static DIGESTS: Mutex<Vec<(PathBuf, Fingerprint, String)>> = Mutex::new(Vec::new());

/// `{version, digest}`: this host's version and the byte digest of the executable it launches
/// for host commands.
pub(crate) fn identity(executable: &Path) -> Result<Json, String> {
    let missing = |err: std::io::Error| format!("host executable {}: {err}", executable.display());
    let file = File::open(executable).map_err(missing)?;
    let fingerprint = Fingerprint::of(&file.metadata().map_err(missing)?);
    let mut digests = DIGESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let position = digests.iter().position(|(path, _, _)| path == executable);
    let digest = match position {
        Some(index) if digests[index].1 == fingerprint => digests[index].2.clone(),
        _ => {
            let digest = reader_digest(file).map_err(missing)?;
            let entry = (executable.to_owned(), fingerprint, digest.clone());
            match position {
                Some(index) => digests[index] = entry,
                None => digests.push(entry),
            }
            digest
        }
    };
    Ok(json!({"version": env!("CARGO_PKG_VERSION"), "digest": digest}))
}

/// Whether a declared `command` argument vector names the host.
pub(crate) fn named_by(command: &Json) -> bool {
    command
        .get(0)
        .and_then(Json::as_str)
        .is_some_and(|executable| executable == NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sh -c <script>`, or `cmd /C <script>` on Windows.
    fn shell(unix: &str, windows: &str) -> Command {
        let (program, flag, script) = if cfg!(windows) {
            ("cmd", "/C", windows)
        } else {
            ("sh", "-c", unix)
        };
        let mut command = Command::new(program);
        command.args([flag, script]);
        command
    }

    fn finished(run: ProgramRun) -> (ExitStatus, Capture, Capture) {
        match run {
            ProgramRun::Finished {
                status,
                stdout,
                stderr,
            } => (status, stdout, stderr),
            ProgramRun::TimedOut => panic!("timed out"),
            ProgramRun::MemoryLimit => panic!("memory limit exceeded"),
        }
    }

    #[test]
    fn a_program_run_reports_both_streams_and_the_exit_code() {
        let mut command = shell(
            "echo out; echo err >&2; exit 3",
            "echo out& echo err>&2& exit 3",
        );
        let run = run_program(
            &mut command,
            Vec::new(),
            Duration::from_secs(20),
            1024,
            None,
        )
        .unwrap();
        let (status, stdout, stderr) = finished(run);
        assert_eq!(exit_code(status), Some(3));
        assert_eq!(String::from_utf8_lossy(&stdout.bytes).trim(), "out");
        assert_eq!(String::from_utf8_lossy(&stderr.bytes).trim(), "err");
        assert!(!stdout.truncated && !stderr.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_run_passes_stdin_and_bounds_its_output() {
        let run = |limit| {
            let mut command = Command::new("cat");
            finished(
                run_program(
                    &mut command,
                    b"abcd".to_vec(),
                    Duration::from_secs(20),
                    limit,
                    None,
                )
                .unwrap(),
            )
            .1
        };
        let whole = run(4);
        assert_eq!(
            (whole.bytes.as_slice(), whole.truncated),
            (&b"abcd"[..], false)
        );
        let cut = run(3);
        assert_eq!((cut.bytes.as_slice(), cut.truncated), (&b"abc"[..], true));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_run_stops_at_its_deadline() {
        let started = Instant::now();
        let mut command = shell("sleep 30", "");
        let run = run_program(
            &mut command,
            Vec::new(),
            Duration::from_millis(200),
            1024,
            None,
        )
        .unwrap();
        assert!(matches!(run, ProgramRun::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    #[ignore = "helper spawned by a_program_run_stops_at_its_memory_limit"]
    fn memory_limit_helper() {
        if env::var_os("ATA_TEST_SPAWN_CHILD").is_some() {
            let exe = env::current_exe().unwrap();
            let mut child = Command::new(exe)
                .args([
                    "--exact",
                    "process::tests::memory_limit_helper",
                    "--ignored",
                    "--nocapture",
                ])
                .env_remove("ATA_TEST_SPAWN_CHILD")
                .spawn()
                .unwrap();
            let _ = child.wait();
            return;
        }
        let mb: usize = env::var("ATA_TEST_ALLOC_MB")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        if mb == 0 {
            return;
        }
        let mut buffer = vec![0u8; mb * 1024 * 1024];
        for page in buffer.chunks_mut(4096) {
            page[0] = 1;
        }
        std::hint::black_box(&buffer);
        thread::sleep(Duration::from_secs(5));
    }

    #[test]
    fn total_memory_and_memory_limit_work_across_platforms() {
        assert!(total_memory_bytes().is_some_and(|total| total > 0));
        assert_eq!(memory_bytes_of_mb(0), None);
        assert_eq!(memory_bytes_of_mb(1), Some(1024 * 1024));

        let exe = env::current_exe().unwrap();
        let started = Instant::now();
        let mut command = Command::new(&exe);
        command
            .args([
                "--exact",
                "process::tests::memory_limit_helper",
                "--ignored",
                "--nocapture",
            ])
            .env("ATA_TEST_ALLOC_MB", "64");
        let run = run_program(
            &mut command,
            Vec::new(),
            Duration::from_secs(10),
            1024,
            Some(24 * 1024 * 1024),
        )
        .unwrap();
        assert!(matches!(run, ProgramRun::MemoryLimit));
        assert!(started.elapsed() < Duration::from_secs(5));

        // Descendant process-tree allocation (direct child stays tiny; grandchild allocates 64 MiB).
        let started = Instant::now();
        let mut child_command = Command::new(&exe);
        child_command
            .args([
                "--exact",
                "process::tests::memory_limit_helper",
                "--ignored",
                "--nocapture",
            ])
            .env("ATA_TEST_SPAWN_CHILD", "1")
            .env("ATA_TEST_ALLOC_MB", "64");
        let child_run = run_program(
            &mut child_command,
            Vec::new(),
            Duration::from_secs(10),
            1024,
            Some(24 * 1024 * 1024),
        )
        .unwrap();
        assert!(matches!(child_run, ProgramRun::MemoryLimit));
        assert!(started.elapsed() < Duration::from_secs(5));

        let mut ok_command = Command::new(&exe);
        ok_command
            .args([
                "--exact",
                "process::tests::memory_limit_helper",
                "--ignored",
                "--nocapture",
            ])
            .env("ATA_TEST_ALLOC_MB", "0");
        let ok_run = run_program(
            &mut ok_command,
            Vec::new(),
            Duration::from_secs(10),
            1024,
            memory_bytes_of_mb(DEFAULT_MEMORY_MB),
        )
        .unwrap();
        let (status, _, _) = finished(ok_run);
        assert!(status.success());
    }

    /// A descendant in its own session outlives the tree and keeps stdout open.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_escaped_output_holder_cannot_outlast_the_deadline() {
        let started = Instant::now();
        let directory = tempfile::tempdir().unwrap();
        let pid = directory.path().join("pid");
        let mut command = shell(
            r#"setsid sh -c 'echo $$ > "$PID_FILE"; exec sleep 30' & while [ ! -s "$PID_FILE" ]; do sleep 0.01; done"#,
            "",
        );
        command.env("PID_FILE", &pid);
        let run =
            run_program(&mut command, Vec::new(), Duration::from_secs(1), 1024, None).unwrap();
        let escaped = std::fs::read_to_string(&pid).unwrap();
        assert!(
            Command::new("kill")
                .arg(escaped.trim())
                .status()
                .unwrap()
                .success()
        );
        assert!(matches!(run, ProgramRun::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_is_just_exiting_is_terminated_without_an_error() {
        for run in 0..300 {
            let mut command = Command::new("true");
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut tree = ProcessTree::spawn(&mut command).unwrap();
            // The pipe closes while the child is exiting, before it can be waited for.
            let mut output = Vec::new();
            tree.stdout
                .take()
                .unwrap()
                .read_to_end(&mut output)
                .unwrap();
            if let Err(err) = tree.terminate() {
                panic!("run {run}: {err}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_of_a_child_that_is_just_exiting_is_killed() {
        for run in 0..20 {
            let mut command = shell("sleep 30 >/dev/null & echo $!", "");
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut tree = ProcessTree::spawn(&mut command).unwrap();
            // Only the direct child holds the pipe, so it closes while that child is exiting.
            let mut pid = String::new();
            tree.stdout
                .take()
                .unwrap()
                .read_to_string(&mut pid)
                .unwrap();
            tree.terminate().unwrap();
            let pid = pid.trim();
            assert!(dead_soon(pid), "run {run}: descendant {pid} survived");
        }
    }

    #[test]
    fn spawn_strips_authority_and_xdg_data_home_env_vars() {
        #[cfg(unix)]
        let mut command = {
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                r#"printf '%s|%s|%s' "${ATA_AUTHORITY_DIR-unset}" "${XDG_DATA_HOME-unset}" "${ATA_TEST_KEEP-unset}""#,
            ]);
            cmd
        };
        #[cfg(windows)]
        let mut command = {
            let mut cmd = Command::new("cmd");
            cmd.args([
                "/C",
                "if defined ATA_AUTHORITY_DIR (echo set) else (echo unset)&if defined XDG_DATA_HOME (echo set) else (echo unset)&echo %ATA_TEST_KEEP%",
            ]);
            cmd
        };
        command
            .env("ATA_AUTHORITY_DIR", "/tmp/secret-authority")
            .env("XDG_DATA_HOME", "/tmp/secret-xdg")
            .env("ATA_TEST_KEEP", "preserved")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut tree = ProcessTree::spawn(&mut command).unwrap();
        let mut output = String::new();
        tree.stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        let status = tree.terminate().unwrap();
        assert!(status.success(), "child exited with {status}");

        #[cfg(unix)]
        assert_eq!(output, "unset|unset|preserved");
        #[cfg(windows)]
        assert_eq!(
            output.lines().map(str::trim).collect::<Vec<_>>(),
            vec!["unset", "unset", "preserved"]
        );
    }
}

/// Host commands (tool protocol §2.4, §5.3): `ata` launches the host executable, never a
/// `PATH` entry, and evidence binds the host identity wherever the host runs.
#[cfg(all(test, unix))]
mod host_command {
    use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, sync::Arc};

    use ata_types::{
        json::serde_json::{Value as Json, json},
        sides::DiscoveredUnit,
    };

    use crate::manifest::tests::inc_fixture;
    use crate::{Tool, manifest::PreparedOutput};

    /// Write an executable fake host, distinguished by `tag`, that discovers the fixture unit.
    fn fake_host(path: &Path, tag: &str) {
        let script = format!(
            "#!/bin/sh\n# {tag}\ncat >/dev/null\necho '{{\"ok\":{{\"units\":[\"inc\"]}}}}'\n"
        );
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn use_host(tool: &mut Tool, path: &Path) {
        Arc::get_mut(&mut tool.0).unwrap().host = Some(path.to_owned());
    }

    #[test]
    fn an_operation_of_a_manifest_with_another_name_learns_that_name() {
        let (temp, _) = inc_fixture(|manifest| {
            manifest["operations"]["discover"]["command"] = json!(["ata", "discover"]);
        });
        let renamed = temp.path().join("other.json");
        fs::rename(temp.path().join(crate::MANIFEST_FILE), &renamed).unwrap();
        let mut tool = Tool::load_manifest(renamed, None).unwrap();
        let host = temp.path().join("host-ata");
        // A host that finds the unit only when it is given the manifest file name.
        fs::write(
            &host,
            "#!/bin/sh\ncat >/dev/null\n[ \"$ATA_MANIFEST_FILE\" = other.json ] && echo '{\"ok\":{\"units\":[\"inc\"]}}'\n",
        )
        .unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o755)).unwrap();
        use_host(&mut tool, &host);
        assert_eq!(tool.0.discover(&json!({})).unwrap()[0].id, "inc");
    }

    #[test]
    fn commands_named_ata_launch_the_host_executable_not_a_path_entry() {
        let decoy = tempfile::tempdir().unwrap();
        let decoy_ata = decoy.path().join("ata");
        fs::write(&decoy_ata, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&decoy_ata, fs::Permissions::from_mode(0o755)).unwrap();
        let path = decoy.path().to_str().unwrap().to_owned();
        let (temp, tool) = inc_fixture(|manifest| {
            manifest["operations"]["discover"]["command"] = json!(["ata", "discover"]);
            let original = &mut manifest["sources"]["original"]["driver"];
            original["command"] = json!(["ata", "driver", "command"]);
            original["env"]["PATH"] = json!(path);
        });
        let mut tool = tool.unwrap();

        // The resolved host executable is the `ata` beside the running one; this test binary has none.
        let err = tool.0.discover(&json!({})).unwrap_err();
        assert!(err.contains("host executable"), "{err}");

        let host = temp.path().join("host-ata");
        fake_host(&host, "host");
        use_host(&mut tool, &host);
        assert_eq!(
            tool.0.discover(&json!({})).unwrap(),
            vec![DiscoveredUnit {
                id: "inc".into(),
                source: "original".into(),
            }]
        );
        let command = tool
            .0
            .command(
                tool.0.source_driver("original").unwrap(),
                &json!({}),
                &Default::default(),
            )
            .unwrap();
        assert_eq!(command.get_program(), host.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["driver", "command"]
        );
    }

    #[test]
    fn evidence_binds_the_host_identity_where_the_host_runs() {
        let revisions = |edit: fn(&mut Json)| {
            let (temp, tool) = inc_fixture(edit);
            let mut tool = tool.unwrap();
            let host = temp.path().join("host-ata");
            use_host(&mut tool, &host);
            fs::write(temp.path().join("operation.py"), "operation").unwrap();
            let root = temp.path().canonicalize().unwrap();
            let workspace = root.join("migrated");
            fs::create_dir_all(&workspace).unwrap();
            fs::write(workspace.join("a.bin"), "artifact").unwrap();
            let prepared = PreparedOutput {
                artifacts: [("a".to_owned(), "a.bin".into())].into(),
                target_artifact: None,
            };
            let mut seen = Vec::new();
            for tag in ["v1", "v2"] {
                fake_host(&host, tag);
                seen.push((
                    tool.0.original_revision(&root, "original").unwrap(),
                    tool.0
                        .target_revision(&root, &workspace, &prepared)
                        .unwrap(),
                    tool.0.checkers().unwrap(),
                ));
            }
            seen
        };

        // A host operation binds the host in target evidence only: the baseline stays valid.
        let seen = revisions(|manifest| {
            manifest["operations"]["discover"]["command"] = json!(["ata", "discover"]);
        });
        assert_eq!(seen[0].0, seen[1].0);
        assert_ne!(seen[0].1, seen[1].1);

        // A host driver on the original side records with the host: its identity binds the baseline.
        let seen = revisions(|manifest| {
            manifest["sources"]["original"]["driver"]["command"] =
                json!(["ata", "driver", "command"]);
        });
        assert_ne!(seen[0].0, seen[1].0);
        assert_ne!(seen[0].1, seen[1].1);

        // A host checker's pinned identity changes with the host; a file-bound checker's does not.
        let seen = revisions(|manifest| {
            manifest["targets"]["target"]["checkers"] = json!({
                "host-check": {"version": "1", "command": ["ata", "check"], "files": []},
                "own-check": {"version": "1", "command": ["python3", "driver.py"], "files": ["driver"]}
            });
        });
        let digests = |index: usize| {
            seen[index]
                .2
                .iter()
                .map(|identity| (identity.name.clone(), identity.digest.clone()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let (before, after) = (digests(0), digests(1));
        assert_ne!(before["host-check"], after["host-check"]);
        assert_eq!(before["own-check"], after["own-check"]);
    }
}
