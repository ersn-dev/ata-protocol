//! Process-tree lifetime for every command ATA launches: tools, drivers, engines, verifiers
//! and agent launchers.
//!
//! On Unix the command starts in its own process group. Once the direct child exits, or when
//! the caller gives up on it, the whole group receives `SIGKILL` before the direct child is
//! reaped, so its PID keeps naming the group until then. A descendant that moved itself to
//! another process group or session is out of reach.
//!
//! On Windows the command runs in a Job Object created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
//! (the child starts suspended until it is assigned); terminating the job kills every process
//! in it.

use std::{
    io,
    process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus},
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

impl ProcessTree {
    /// Spawn `command` as the root of a new process tree.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        let (child, (stdin, stdout, stderr)) = {
            use std::os::unix::process::CommandExt as _;
            let mut child = command.process_group(0).spawn()?;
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

    /// The direct child's exit status once it has exited. Its remaining tree is killed first,
    /// so pipes that descendants inherited reach end of file.
    pub fn try_finish(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_some() {
            return Ok(self.status);
        }
        #[cfg(unix)]
        let exited = {
            use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
            // `NOWAIT` leaves the child unreaped, so its PID still names the group.
            waitid(
                WaitId::Pid(Pid::from_child(&self.child)),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            )?
            .is_some()
        };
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
            use rustix::process::{Pid, Signal, kill_process_group};
            let killed = match kill_process_group(Pid::from_child(&self.child), Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
                Err(error) => Err(io::Error::from(error)),
            };
            // The direct child may have left the group; it is still unreaped, so its PID is ours.
            let _ = self.child.kill();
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

impl Drop for ProcessTree {
    fn drop(&mut self) {
        let _ = self.terminate();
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
