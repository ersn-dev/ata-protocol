//! The run directory of the `command` driver: empty, or with copies of `run_files` that are put
//! back between scenarios (data-model §2.7).

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use ata_host::{
    folder::is_left_out,
    working_copy::{
        COARSE_TICK, Root, Source, Stamps, differing, fill_since, put_back_since, remove_all,
        replace_paths, stamps_since,
    },
};
use tempfile::TempDir;

/// The name of the run directory.
const NAME: &str = "run-directory";
/// How the temporary folders that hold copies are named.
const PREFIX: &str = "ata-command-copy-";
/// What is shown instead of the path of a run directory with `run_files`.
const SHOWN: &[u8] = b"/run-directory";

/// The directory that the programs of one scenario run in.
pub(super) struct RunDirectory {
    pub(super) path: PathBuf,
    /// How a program can write `path`, when that is replaced.
    spellings: Vec<Vec<u8>>,
    /// Removes a directory that is for this scenario only.
    _own: Option<TempDir>,
}

impl RunDirectory {
    /// A new, empty directory. Its path stays in what the programs print.
    pub(super) fn empty() -> io::Result<Self> {
        let own = private_directory("ata-command-")?;
        Ok(Self {
            path: own.path().to_owned(),
            spellings: Vec::new(),
            _own: Some(own),
        })
    }

    /// The directory at `path`, which differs from run to run and is therefore not shown.
    fn copied(path: PathBuf) -> io::Result<Self> {
        let bytes = |path: &Path| path.as_os_str().as_encoded_bytes().to_owned();
        let resolved = bytes(&path.canonicalize()?);
        let mut spellings = vec![bytes(&path)];
        // Windows puts this before a resolved path, and many programs take it away.
        spellings.extend(resolved.strip_prefix(br"\\?\").map(<[u8]>::to_owned));
        spellings.push(resolved);
        Ok(Self {
            path,
            spellings,
            _own: None,
        })
    }

    /// What a program wrote, without the path of a directory that has copies.
    pub(super) fn outward(&self, bytes: Vec<u8>) -> Vec<u8> {
        replace_paths(bytes, &self.spellings, SHOWN, name_goes_on)
    }
}

/// Whether the last name of a path goes on with `after`, which makes it the name of another file.
fn name_goes_on(after: &[u8]) -> bool {
    // These are also in names, but alone they end a sentence or a part of it.
    let marks = after.iter().take_while(|byte| b".-".contains(byte)).count();
    let after = &after[marks..];
    // Long enough for one character. Not only ASCII: some programs put the path in ‘’.
    let start = after[..after.len().min(4)].utf8_chunks().next();
    let next = start.and_then(|chunk| chunk.valid().chars().next());
    next.is_some_and(|next| next.is_alphanumeric() || next == '_')
}

/// The copies of `run_files`, which the scenarios of a session use one after the other.
pub(super) struct RunCopy {
    sources: Vec<Source>,
    /// The folder around the run directory. A program may write to `..` as well.
    around: PathBuf,
    /// Files modified since this time are hashed to catch same-tick, same-length edits.
    started: SystemTime,
    /// What is in `around` before a scenario.
    before: Stamps,
    /// The temporary folder with all this; removed on drop.
    _root: Root,
}

impl RunCopy {
    /// Copy `run_files`, a map from paths in the run directory to files and folders. What
    /// `ignored_names` names is not copied.
    pub(super) fn new(
        run_files: &BTreeMap<PathBuf, PathBuf>,
        ignored_names: &[String],
    ) -> io::Result<Self> {
        let leave_out = |path: &Path| {
            let name = path.file_name();
            name.is_some_and(|name| is_left_out(name, ignored_names))
        };
        let sources = run_files
            .iter()
            .map(|(to, from)| Source::read(from.clone(), Path::new(NAME).join(to), leave_out));
        let sources = sources.collect::<Result<_, _>>()?;
        let root = Root::new(private_directory(PREFIX)?.keep(), PREFIX)?;
        // First, because it can take the room that this copy needs.
        root.remove_abandoned();
        let started = SystemTime::now()
            .checked_sub(COARSE_TICK)
            .unwrap_or(UNIX_EPOCH);
        let mut copy = Self {
            sources,
            around: root.path.join("copy"),
            started,
            before: Stamps::new(),
            _root: root,
        };
        copy.fill()?;
        Ok(copy)
    }

    /// Make the whole copy anew, at the same path.
    fn fill(&mut self) -> io::Result<()> {
        remove_all(&self.around)?;
        fs::create_dir_all(self.around.join(NAME))?;
        self.before = fill_since(&self.around, &self.sources, self.started)?;
        Ok(())
    }

    /// Undo everything that the last scenario did.
    pub(super) fn renew(&mut self) -> io::Result<()> {
        let is_back = stamps_since(&self.around, |_| false, self.started).and_then(|after| {
            let differing = differing(&self.before, &after);
            put_back_since(
                &self.around,
                &self.sources,
                &mut self.before,
                &differing,
                Some(self.started),
            )
        });
        // A new copy takes longer, but it does not matter what is left of this one.
        if is_back.unwrap_or(false) {
            return Ok(());
        }
        self.fill()
    }

    /// The run directory for the next scenario.
    pub(super) fn directory(&self) -> io::Result<RunDirectory> {
        RunDirectory::copied(self.around.join(NAME))
    }
}

/// A new temporary folder that only this user can enter.
fn private_directory(prefix: &str) -> io::Result<TempDir> {
    tempfile::Builder::new().prefix(prefix).tempdir()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn both_spellings_of_the_path_are_replaced() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().canonicalize().unwrap().join("real");
        let link = root.path().join("link");
        fs::create_dir_all(real.join(NAME)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let directory = RunDirectory::copied(link.join(NAME)).unwrap();
        for path in [real.join(NAME), link.join(NAME)] {
            let path = path.to_str().unwrap();
            for (after, replaced) in [
                ("", true),
                ("/a.py\", line 1", true),
                ("\\n", true),
                (".\n", true),
                ("’: No such file", true),
                ("2/a.py", false),
                ("-old", false),
                (".bak", false),
                ("é", false),
            ] {
                let shown = directory.outward(format!("\u{1b}[1m{path}{after}").into());
                let path = if replaced { "/run-directory" } else { path };
                let expected = format!("\u{1b}[1m{path}{after}");
                assert_eq!(String::from_utf8(shown).unwrap(), expected);
            }
        }
    }
}
