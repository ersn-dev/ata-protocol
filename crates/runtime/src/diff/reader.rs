//! `--read-with PATTERN=COMMAND`: compare what a command shows of a file instead of its bytes, as
//! Git does with `textconv`. A database, for example, can hold the same rows in other bytes.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use ata_host::{DEFAULT_MEMORY_MB, ProgramRun, memory_bytes_of_mb, run_program};
use ata_types::api::ApiError;

use super::{
    copies::{Copies, ProjectCopy},
    input::Program,
    invalid,
};

/// Stands for the file in the command.
const FILE: &str = "{}";
/// How much a command may show of one file.
const MOST: usize = 64 << 20;
/// What SQLite puts after the name of a database for the files beside it. Changes can be in them
/// alone when a program ended without closing the database.
const BESIDE_DATABASE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// The database that the file at `path` belongs to, if its name is that of such a file.
pub(crate) fn database_of(path: &Path) -> Option<PathBuf> {
    let path = path.to_str()?;
    let database = BESIDE_DATABASE
        .iter()
        .find_map(|end| path.strip_suffix(end))?;
    Some(database.into())
}

/// Which files are shown by which command.
#[derive(Debug)]
pub(super) struct Reader {
    pattern: String,
    program: Program,
    timeout: Duration,
    memory_mb: u64,
    used: AtomicBool,
}

impl Reader {
    pub(super) fn resolve(
        text: &str,
        directory: &Path,
        timeout: Duration,
        memory_mb: u64,
    ) -> Result<Self, ApiError> {
        let parts = text
            .split_once('=')
            .filter(|(pattern, _)| !pattern.is_empty());
        let (pattern, command) = parts.ok_or_else(|| {
            invalid(format!(
                "--read-with {text}: write the file and the command that shows it, as in \"stock.db=sqlite3 {FILE} .dump\""
            ))
        })?;
        let mut program = Program::resolve("--read-with", command, directory)?;
        if !program.arguments.iter().any(|word| word.contains(FILE)) {
            program.arguments.push(FILE.to_owned());
        }
        Ok(Self {
            pattern: pattern.trim_start_matches("./").to_owned(),
            program,
            timeout,
            memory_mb,
            used: AtomicBool::new(false),
        })
    }

    /// Whether it shows the file at `path` from the project folder. A pattern without `/` is for
    /// files of that name in every folder.
    pub(super) fn is_for(&self, path: &Path) -> bool {
        let path = path.to_string_lossy().replace('\\', "/");
        let name = path.rsplit('/').next().unwrap_or(&path);
        let text = if self.pattern.contains('/') {
            &path
        } else {
            name
        };
        let matches = matches(&self.pattern, text);
        if matches {
            self.used.store(true, Ordering::Relaxed);
        }
        matches
    }

    /// The pattern when no file was shown.
    pub(super) fn unused(&self) -> Option<String> {
        (!self.used.load(Ordering::Relaxed)).then(|| self.pattern.clone())
    }

    /// What the command prints for the file at `path` in `copy`.
    pub(super) fn read(
        &self,
        copies: &Copies,
        copy: &ProjectCopy,
        path: &Path,
    ) -> Result<Vec<u8>, String> {
        let failed = |reason: String| format!("--read-with of {}: {reason}", path.display());
        let file = path
            .to_str()
            .ok_or_else(|| failed("its name is not Unicode".into()))?;
        // Not an option, whatever its name is.
        let file = format!("./{file}");
        let arguments = self.program.arguments.iter();
        let mut command = Command::new(copy.executable(copies, &self.program.executable));
        command
            .args(arguments.map(|word| word.replace(FILE, &file)))
            .env("PWD", &copy.folder)
            .current_dir(&copy.folder);
        let run = run_program(
            &mut command,
            Vec::new(),
            self.timeout,
            MOST,
            memory_bytes_of_mb(self.memory_mb),
        );
        match run.map_err(|err| failed(format!("the command could not run: {err}")))? {
            ProgramRun::Finished { status, stdout, .. } if status.success() => {
                if stdout.truncated {
                    return Err(failed(format!(
                        "it shows more than {} MB; let it show less, such as one table",
                        MOST >> 20
                    )));
                }
                Ok(copy.outward(copies, stdout.bytes))
            }
            ProgramRun::Finished { status, stderr, .. } => {
                let stderr = String::from_utf8_lossy(&stderr.bytes);
                let last = stderr.trim().lines().last().unwrap_or_default().to_owned();
                Err(failed(format!("the command failed, {status}: {last}")))
            }
            ProgramRun::TimedOut => Err(failed(format!(
                "the command did not finish within {} s",
                self.timeout.as_secs()
            ))),
            ProgramRun::MemoryLimit => Err(failed(format!(
                "the command exceeded the memory limit ({} MiB)",
                self.memory_mb
            ))),
        }
    }
}

/// Refuse a `--read-with` that could not be used in `directory`.
pub(crate) fn check_reader(text: &str, directory: &Path) -> Result<(), ApiError> {
    Reader::resolve(text, directory, Duration::ZERO, DEFAULT_MEMORY_MB).map(drop)
}

/// Whether `text` is `pattern`, in which `*` stands for anything but `/`.
pub(crate) fn matches(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((start, rest)) => text.strip_prefix(start).is_some_and(|text| {
            let end = text.find('/').unwrap_or(text.len());
            let mut ends = text
                .char_indices()
                .map(|(index, _)| index)
                .chain([text.len()]);
            ends.any(|index| index <= end && matches(rest, &text[index..]))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_names_files() {
        for (pattern, path, expected) in [
            ("stock.db", "stock.db", true),
            ("./stock.db", "stock.db", true),
            ("stock.db", "data/stock.db", true),
            ("data/stock.db", "stock.db", false),
            ("*.db", "data/é.db", true),
            ("*.db", "stock.db-wal", false),
            ("data/*.json", "data/a.json", true),
            ("data/*.json", "data/deep/a.json", false),
            ("a*b*c", "a1b2bc", true),
            ("a*b*c", "a1b2", false),
        ] {
            // The program is on `PATH` wherever these tests run.
            let text = format!("{pattern}=rustc");
            let reader =
                Reader::resolve(&text, Path::new("."), Duration::ZERO, DEFAULT_MEMORY_MB).unwrap();
            assert_eq!(reader.is_for(Path::new(path)), expected, "{pattern} {path}");
            assert_eq!(reader.unused().is_none(), expected);
            assert_eq!(reader.program.arguments, ["{}"]);
        }
        for broken in ["stock.db", "=rustc", "a=", "a=no-such-program-here"] {
            assert!(
                Reader::resolve(broken, Path::new("."), Duration::ZERO, DEFAULT_MEMORY_MB).is_err(),
                "{broken}"
            );
        }
    }
}
