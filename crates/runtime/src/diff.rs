//! `ata diff OLD NEW`: run two programs on the same inputs and group where they differ. Needs no
//! session and writes no state; the result helps while writing and is never gate evidence.
//!
//! - `input`: the two command lines and the inputs, from a folder of samples or JSON lines.
//! - `group`: where two outputs first differ, and which differences look alike.

mod group;
mod input;

pub use group::{Group, LineDifference, Stream, first_difference};
pub(crate) use input::text_or_bytes;
pub use input::{ProgramInput, read_inputs, read_samples};

use std::{path::PathBuf, process::Command, time::Duration};

use ata_host::{ProgramRun, exit_code, run_program};
use ata_types::api::{ApiError, ErrorCode};

use group::Groups;
use input::Program;

/// Bound on each captured stream; an input whose output exceeds it is not compared.
const MAX_CAPTURE: usize = 4 << 20;

/// Two programs to run on the same inputs.
#[derive(Debug)]
pub struct DiffRequest {
    /// Command line of the program that defines the behavior.
    pub old: String,
    /// Command line of the program that must behave the same.
    pub new: String,
    /// The folder both programs run in.
    pub directory: PathBuf,
    /// What each program is given, one run per input and side.
    pub inputs: Vec<ProgramInput>,
    /// Bound on each run.
    pub timeout: Duration,
}

/// How a program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum End {
    /// It exited with this code.
    Code(i64),
    /// A POSIX signal ended it.
    Signal(i32),
}

/// What one run of a program did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramOutput {
    /// Bytes written to stdout.
    pub stdout: Vec<u8>,
    /// Bytes written to stderr.
    pub stderr: Vec<u8>,
    /// How it ended.
    pub end: End,
}

/// The comparison of two programs. Every input is the same, different or not checked.
#[derive(Debug)]
pub struct DiffReport {
    /// The inputs, in the order they ran.
    pub inputs: Vec<ProgramInput>,
    /// How many inputs gave the same output and ending on both sides.
    pub same: usize,
    /// The differences that look alike, most frequent first.
    pub groups: Vec<Group>,
    /// Inputs without a result on both sides: their index and why.
    pub not_checked: Vec<(usize, String)>,
    /// Whether the old program failed on every input it finished.
    pub old_always_failed: bool,
}

/// What a comparison says as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every input was checked and none differs.
    NoDifference,
    /// At least one input differs.
    Difference,
    /// No input differs, but at least one was not checked.
    NotChecked,
}

impl DiffReport {
    /// How many inputs differ.
    pub fn different(&self) -> usize {
        self.groups.iter().map(|group| group.inputs.len()).sum()
    }

    /// The overall result. An unchecked input never counts as a match.
    pub fn verdict(&self) -> Verdict {
        if !self.groups.is_empty() {
            Verdict::Difference
        } else if !self.not_checked.is_empty() {
            Verdict::NotChecked
        } else {
            Verdict::NoDifference
        }
    }

    /// Whether nothing differs only because both programs failed on every input.
    pub fn both_always_failed(&self) -> bool {
        self.old_always_failed && self.verdict() == Verdict::NoDifference
    }

    /// What this comparison does not say.
    pub fn notes(&self) -> Vec<&'static str> {
        let mut notes = vec![
            "Only these inputs were compared. Files the programs write were not, and each program can see the files the other left.",
        ];
        if !self.groups.is_empty() {
            notes.push(
                "Only the first differing line is shown, and one group can hold more than one mistake. --json lists every input of a group.",
            );
        }
        if self.both_always_failed() {
            notes.push("Both programs failed on every input, in the same way.");
        } else if self.old_always_failed {
            notes.push("The old program failed on every input. Check its command and the inputs.");
        }
        notes
    }

    /// What to do next.
    pub fn next(&self) -> &'static str {
        match self.verdict() {
            Verdict::NoDifference if self.old_always_failed => {
                "check the commands and the inputs, or add an input that works"
            }
            Verdict::NoDifference => "add more inputs, or continue with the next part",
            Verdict::Difference => "fix the new program, then run the same command again",
            Verdict::NotChecked => {
                "change what kept these inputs from being checked, then run the same command again"
            }
        }
    }
}

/// Run both programs once per input, one after the other, and compare what they did.
pub fn diff(request: DiffRequest) -> Result<DiffReport, ApiError> {
    if request.inputs.is_empty() {
        return Err(invalid("no inputs to compare"));
    }
    let directory = request
        .directory
        .canonicalize()
        .map_err(|err| invalid(format!("{}: {err}", request.directory.display())))?;
    let old = Program::resolve("old", &request.old, &directory)?;
    let new = Program::resolve("new", &request.new, &directory)?;
    let mut same = 0;
    let mut groups = Groups::default();
    let mut not_checked = Vec::new();
    let (mut finished, mut failed) = (0, 0);
    for (index, input) in request.inputs.iter().enumerate() {
        let before = match old.run(input, request.timeout) {
            Ok(output) => output,
            Err(reason) => {
                not_checked.push((index, reason));
                continue;
            }
        };
        finished += 1;
        failed += usize::from(before.end != End::Code(0));
        match new.run(input, request.timeout) {
            Ok(after) if after == before => same += 1,
            Ok(after) => groups.add(index, input.size(), before, after),
            Err(reason) => not_checked.push((index, reason)),
        }
    }
    Ok(DiffReport {
        inputs: request.inputs,
        same,
        groups: groups.finish(),
        not_checked,
        old_always_failed: finished > 0 && failed == finished,
    })
}

impl Program {
    /// Run the program on one input. The error says why the run gave no result.
    fn run(&self, input: &ProgramInput, timeout: Duration) -> Result<ProgramOutput, String> {
        let mut command = Command::new(&self.executable);
        command
            .args(&self.arguments)
            .args(&input.args)
            .envs(&input.env)
            .current_dir(&self.directory);
        let side = self.side;
        let run = run_program(&mut command, input.stdin.clone(), timeout, MAX_CAPTURE)
            .map_err(|err| format!("the {side} program could not run: {err}"))?;
        let ProgramRun::Finished {
            status,
            stdout,
            stderr,
        } = run
        else {
            return Err(format!(
                "the {side} program did not finish within {} s",
                timeout.as_secs()
            ));
        };
        for (name, capture) in [("stdout", &stdout), ("stderr", &stderr)] {
            if capture.truncated {
                return Err(format!(
                    "the {side} program wrote more than {MAX_CAPTURE} bytes to {name}"
                ));
            }
        }
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;
        let Some(end) = exit_code(status).map(End::Code).or(signal.map(End::Signal)) else {
            return Err(format!("the {side} program ended without a status"));
        };
        Ok(ProgramOutput {
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            end,
        })
    }
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `rustc` and `cargo` are on `PATH` wherever these tests run, on every platform.
    fn request(old: &str, new: &str, args: &[&str]) -> DiffRequest {
        DiffRequest {
            old: old.into(),
            new: new.into(),
            directory: ".".into(),
            inputs: vec![ProgramInput {
                args: args.iter().map(|&arg| arg.to_owned()).collect(),
                ..ProgramInput::default()
            }],
            timeout: Duration::from_secs(60),
        }
    }

    #[test]
    fn two_programs_are_run_and_compared() {
        let same = diff(request("rustc", "rustc", &["--version"])).unwrap();
        assert_eq!((same.same, same.verdict()), (1, Verdict::NoDifference));
        assert!(!same.old_always_failed);

        let different = diff(request("rustc", "cargo", &["--version"])).unwrap();
        assert_eq!(different.verdict(), Verdict::Difference);
        assert_eq!(different.groups[0].differs, [Stream::Stdout]);
        assert_eq!(different.different(), 1);

        let failed = diff(request("rustc", "rustc", &["--no-such-option"])).unwrap();
        assert_eq!(failed.verdict(), Verdict::NoDifference);
        assert!(failed.old_always_failed);
    }

    #[test]
    fn nothing_to_compare_is_an_error() {
        let mut empty = request("rustc", "rustc", &[]);
        empty.inputs.clear();
        assert_eq!(diff(empty).unwrap_err().message, "no inputs to compare");
        let missing = diff(request("rustc", "no-such-program-here", &[])).unwrap_err();
        assert!(
            missing.message.starts_with("new program: "),
            "{}",
            missing.message
        );
    }

    #[test]
    fn an_input_that_cannot_start_does_not_lose_the_others() {
        let mut request = request("rustc", "cargo", &["--version"]);
        request.inputs.push(ProgramInput {
            args: vec!["x".repeat(4 << 20)],
            ..ProgramInput::default()
        });
        let report = diff(request).unwrap();
        assert_eq!(report.different(), 1);
        assert_eq!(report.not_checked.len(), 1);
        let reason = &report.not_checked[0].1;
        assert!(
            reason.starts_with("the old program could not run: "),
            "{reason}"
        );
    }

    #[test]
    fn an_unchecked_input_is_never_a_match() {
        let report = |groups, not_checked| DiffReport {
            inputs: Vec::new(),
            same: 5,
            groups,
            not_checked,
            old_always_failed: false,
        };
        let unchecked = || vec![(0, "slow".to_owned())];
        assert_eq!(
            report(Vec::new(), unchecked()).verdict(),
            Verdict::NotChecked
        );
        let output = |stdout: &str| ProgramOutput {
            stdout: stdout.into(),
            stderr: Vec::new(),
            end: End::Code(0),
        };
        let mut groups = Groups::default();
        groups.add(1, 1, output("a"), output("b"));
        assert_eq!(
            report(groups.finish(), unchecked()).verdict(),
            Verdict::Difference
        );
    }
}
