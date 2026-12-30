//! The run directory of the shipped drivers: empty, or with copies of `run_files` that are put
//! back between scenarios, and the files that a scenario leaves in it (data-model §2.7).

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write as _},
    ops::Bound,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use ata_host::{
    folder::{is_left_out, slash_path as lossy_slash_path},
    working_copy::{
        COARSE_TICK, Kind, Root, Source, Stamps, differing, fill_since, is_unchanged,
        put_back_since, remove_all, replace_paths, stamps, stamps_since,
    },
};
use ata_types::{
    json::serde_json::{Map, Value as Json, json},
    value::{Data, Value},
};
use tempfile::TempDir;

/// Bound on each declared output file, on all changed files together, and on each stream that the
/// `command` driver captures; a larger capture fails the scenario. Non-normative.
pub(super) const MAX_CAPTURE: usize = 4 << 20;

/// The name of the run directory.
const NAME: &str = "run-directory";
/// How the temporary folders that hold copies are named.
const PREFIX: &str = "ata-command-copy-";
/// What is shown instead of the path of a run directory with `run_files`.
const SHOWN: &[u8] = b"/run-directory";

/// What is at a path of the run directory, where the scenario started with something else.
enum Change {
    /// A file with this content, as it was written.
    File(Vec<u8>),
    /// A symbolic link with this text.
    Link(String),
    /// A folder without entries.
    EmptyFolder,
    /// Nothing, where a file, a link or an empty folder was.
    Gone,
}

/// The directory that the programs of one scenario run in.
pub(super) struct RunDirectory {
    pub(super) path: PathBuf,
    /// How a program can write `path`, when that is replaced.
    spellings: Vec<Vec<u8>>,
    /// Files modified since this time are hashed when reading stamps for staged files.
    started: SystemTime,
    /// Per-scenario baseline of `around`, initialized lazily when a step stages input files.
    baseline: Option<Stamps>,
    /// Exact bytes of per-step staged input files, keyed by run-directory-relative path.
    staged: BTreeMap<PathBuf, Vec<u8>>,
    /// Removes a directory that is for this scenario only.
    _own: Option<TempDir>,
}

impl RunDirectory {
    /// A new, empty directory. Its path stays in what the programs print.
    pub(super) fn empty() -> io::Result<Self> {
        let own = private_directory("ata-command-")?;
        let started = SystemTime::now()
            .checked_sub(COARSE_TICK)
            .unwrap_or(UNIX_EPOCH);
        Ok(Self {
            path: own.path().to_owned(),
            spellings: Vec::new(),
            started,
            baseline: None,
            staged: BTreeMap::new(),
            _own: Some(own),
        })
    }

    /// The directory at `path`, which differs from run to run and is therefore not shown.
    fn copied(path: PathBuf, started: SystemTime) -> io::Result<Self> {
        let bytes = |path: &Path| path.as_os_str().as_encoded_bytes().to_owned();
        let resolved = bytes(&path.canonicalize()?);
        let mut spellings = vec![bytes(&path)];
        // Windows puts this before a resolved path, and many programs take it away.
        spellings.extend(resolved.strip_prefix(br"\\?\").map(<[u8]>::to_owned));
        spellings.push(resolved);
        Ok(Self {
            path,
            spellings,
            started,
            baseline: None,
            staged: BTreeMap::new(),
            _own: None,
        })
    }

    /// Stage per-step input `files` into the run directory before launching a program, updating
    /// this scenario's `changed_files` baseline so untouched input files are not reported as
    /// changed while leaving `RunCopy`'s pristine baseline and sources intact.
    pub(super) fn stage_files(
        &mut self,
        copy: Option<&RunCopy>,
        files: &BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<(), String> {
        if files.is_empty() {
            return Ok(());
        }
        let (around, start, base, started) = match copy {
            None => (self.path.as_path(), Path::new(""), None, self.started),
            Some(copy) => (
                copy.around.as_path(),
                Path::new(NAME),
                Some(&copy.before),
                copy.started,
            ),
        };
        let failed =
            |rel: &Path, err: io::Error| format!("run input file {}: {err}", lossy_slash_path(rel));
        let root_meta = fs::metadata(&self.path).map_err(|err| failed(Path::new("."), err))?;
        if !root_meta.is_dir() {
            return Err("run directory is not a directory".into());
        }
        // Check all paths before touching disk so a collision fails without partial writes.
        for rel in files.keys() {
            let mut cur = self.path.clone();
            let mut rel_dir = PathBuf::new();
            if let Some(parent) = rel.parent() {
                for component in parent.components() {
                    cur.push(component);
                    rel_dir.push(component);
                    match fs::symlink_metadata(&cur) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                        Ok(meta) if meta.is_symlink() => {
                            return Err(format!(
                                "run input file {}: parent {} is a symlink",
                                lossy_slash_path(rel),
                                lossy_slash_path(&rel_dir),
                            ));
                        }
                        Ok(meta) if meta.is_dir() => {}
                        Ok(_) => {
                            return Err(format!(
                                "run input file {}: parent {} is not a directory",
                                lossy_slash_path(rel),
                                lossy_slash_path(&rel_dir),
                            ));
                        }
                        Err(err) => return Err(failed(rel, err)),
                    }
                }
            }
            let dest = self.path.join(rel);
            match fs::symlink_metadata(&dest) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(meta) if meta.is_symlink() => {
                    return Err(format!(
                        "run input file {} cannot write through a symlink",
                        lossy_slash_path(rel),
                    ));
                }
                Ok(meta) if meta.is_dir() => {
                    return Err(format!(
                        "run input file {} collides with a directory",
                        lossy_slash_path(rel),
                    ));
                }
                Ok(meta) if meta.is_file() => {}
                Ok(_) => {
                    return Err(format!(
                        "run input file {} collides with a non-regular file",
                        lossy_slash_path(rel),
                    ));
                }
                Err(err) => return Err(failed(rel, err)),
            }
        }
        let mut new_dirs = Vec::new();
        for (rel, content) in files {
            let mut cur = self.path.clone();
            let mut rel_dir = PathBuf::new();
            if let Some(parent) = rel.parent() {
                for component in parent.components() {
                    cur.push(component);
                    rel_dir.push(component);
                    match fs::symlink_metadata(&cur) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            fs::create_dir(&cur).map_err(|err| failed(rel, err))?;
                            new_dirs.push(start.join(&rel_dir));
                        }
                        Ok(meta) if meta.is_dir() && !meta.is_symlink() => {}
                        Ok(meta) if meta.is_symlink() => {
                            return Err(format!(
                                "run input file {}: parent {} is a symlink",
                                lossy_slash_path(rel),
                                lossy_slash_path(&rel_dir),
                            ));
                        }
                        Ok(_) => {
                            return Err(format!(
                                "run input file {}: parent {} is not a directory",
                                lossy_slash_path(rel),
                                lossy_slash_path(&rel_dir),
                            ));
                        }
                        Err(err) => return Err(failed(rel, err)),
                    }
                }
            }
            let dest = self.path.join(rel);
            match fs::symlink_metadata(&dest) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(meta) if meta.is_file() && !meta.is_symlink() => {
                    remove_regular_file(&dest).map_err(|err| failed(rel, err))?;
                }
                Ok(meta) if meta.is_symlink() => {
                    return Err(format!(
                        "run input file {} cannot write through a symlink",
                        lossy_slash_path(rel),
                    ));
                }
                Ok(meta) if meta.is_dir() => {
                    return Err(format!(
                        "run input file {} collides with a directory",
                        lossy_slash_path(rel),
                    ));
                }
                Ok(_) => {
                    return Err(format!(
                        "run input file {} collides with a non-regular file",
                        lossy_slash_path(rel),
                    ));
                }
                Err(err) => return Err(failed(rel, err)),
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
                .map_err(|err| failed(rel, err))?;
            file.write_all(content).map_err(|err| failed(rel, err))?;
            file.flush().map_err(|err| failed(rel, err))?;
        }
        let after_stage =
            stamps_since(around, |_| false, started).map_err(|err| err.to_string())?;
        let baseline = self
            .baseline
            .get_or_insert_with(|| base.cloned().unwrap_or_default());
        for dir in new_dirs {
            if let Some(stamp) = after_stage.get(&dir) {
                baseline.insert(dir, stamp.clone());
            }
        }
        for (rel, content) in files {
            let around_rel = start.join(rel);
            if let Some(stamp) = after_stage.get(&around_rel) {
                baseline.insert(around_rel, stamp.clone());
            }
            self.staged.insert(rel.clone(), content.clone());
        }
        Ok(())
    }

    /// What a program wrote, without the path of a directory that has copies.
    pub(super) fn outward(&self, bytes: Vec<u8>) -> Vec<u8> {
        replace_paths(bytes, &self.spellings, SHOWN, name_goes_on)
    }

    /// [`Self::outward`] for text.
    pub(super) fn outward_text(&self, text: String) -> String {
        String::from_utf8(self.outward(text.into_bytes())).expect("a whole path was replaced")
    }

    /// The component `files`: those of `output_files` that are there, in this order. `content` is
    /// how the bytes of a file are given, without the path of the directory.
    pub(super) fn files(
        &self,
        output_files: &[(String, PathBuf)],
        content: impl Fn(Vec<u8>) -> Json,
    ) -> Result<Json, String> {
        let mut entries = Vec::new();
        for (name, path) in output_files {
            let path = self.path.join(path);
            let failed = |err: io::Error| format!("output file {name:?}: {err}");
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(failed(err)),
            };
            if !metadata.is_file() {
                return Err(format!("output file {name:?} is not a regular file"));
            }
            if metadata.len() > MAX_CAPTURE as u64 {
                return Err(format!("output file {name:?} exceeds {MAX_CAPTURE} bytes"));
            }
            let content = content(fs::read(&path).map_err(failed)?);
            entries.push((name.clone(), content));
        }
        Ok(map(entries))
    }

    /// The component `changed_files`: everything that the scenario changed so far, in order of the
    /// paths. `copy` is what the directory was made of. What `ignored_names` names does not count.
    /// `content` is as in [`Self::files`].
    pub(super) fn changed_files(
        &self,
        copy: Option<&RunCopy>,
        ignored_names: &[String],
        content: impl Fn(Vec<u8>) -> Json,
    ) -> Result<Json, String> {
        let changes = self
            .changes(copy, ignored_names, MAX_CAPTURE as u64)
            .map_err(|err| format!("changed files: {err}"))?;
        let entries = changes.into_iter().map(|(path, change)| {
            let change = match change {
                Change::File(bytes) => content(bytes),
                Change::Link(target) => json!({"$map": [["link", target]]}),
                Change::EmptyFolder => json!({"$map": [["folder", true]]}),
                Change::Gone => Json::Null,
            };
            (path, change)
        });
        Ok(map(entries))
    }

    /// What the scenario changed so far, by path with `/` between its names. All changed files
    /// together may hold at most `room` bytes. The error says why the changes cannot be told.
    fn changes(
        &self,
        copy: Option<&RunCopy>,
        ignored_names: &[String],
        mut room: u64,
    ) -> Result<BTreeMap<String, Change>, String> {
        let empty = Stamps::new();
        let (around, start, base, sources) = match copy {
            None => (self.path.as_path(), Path::new(""), &empty, &[][..]),
            Some(copy) => (
                copy.around.as_path(),
                Path::new(NAME),
                &copy.before,
                &copy.sources[..],
            ),
        };
        let before = self.baseline.as_ref().unwrap_or(base);
        let started = copy.map_or(self.started, |copy| copy.started);
        let failed = |path: &Path, err: io::Error| format!("{}: {err}", path.display());
        // A program can remove the directory that it runs in.
        let after = if self.path.exists() {
            can_enter(&self.path).map_err(|err| failed(Path::new("."), err))?;
            match copy {
                None if self.baseline.is_none() => stamps(around, |_| false),
                _ => stamps_since(around, |_| false, started),
            }
            .map_err(|err| err.to_string())?
        } else {
            Stamps::new()
        };
        // The path from the run directory, for what counts.
        let counted = |path: &Path| -> Option<PathBuf> {
            let inner = path.strip_prefix(start).ok()?;
            let left_out = inner.iter().any(|name| is_left_out(name, ignored_names));
            (!left_out && !inner.as_os_str().is_empty()).then(|| inner.to_owned())
        };
        let is_empty_folder = |stamps: &Stamps, folder: &Path| {
            let after = (Bound::Excluded(folder), Bound::Unbounded);
            stamps.get(folder).map(|stamp| stamp.kind) == Some(Kind::Folder)
                && stamps
                    .range::<Path, _>(after)
                    .take_while(|(path, _)| path.starts_with(folder))
                    .all(|(path, _)| counted(path).is_none())
        };
        let mut changes = BTreeMap::new();
        for (path, was, is) in differing(before, &after) {
            let Some(inner) = counted(&path) else {
                continue;
            };
            let there = around.join(&path);
            let (was, kind) = (was.map(|stamp| stamp.kind), is.as_ref().map(|is| is.kind));
            let same = || {
                if let Some(expected) = self.staged.get(&inner) {
                    return if is
                        .as_ref()
                        .is_some_and(|stamp| stamp.size() != expected.len() as u64)
                    {
                        Ok(false)
                    } else {
                        fs::read(&there)
                            .map(|actual| actual == *expected)
                            .map_err(|err| failed(&inner, err))
                    };
                }
                is_unchanged(around, sources, &path).map_err(|err| failed(&inner, err))
            };
            let change = match kind {
                None if was != Some(Kind::Folder) || is_empty_folder(before, &path) => {
                    Some(Change::Gone)
                }
                None => None,
                Some(Kind::Folder) => {
                    // What is in a locked folder cannot be told from what is gone.
                    can_enter(&there).map_err(|err| failed(&inner, err))?;
                    (is_empty_folder(&after, &path) && !is_empty_folder(before, &path))
                        .then_some(Change::EmptyFolder)
                }
                Some(Kind::File) if was == Some(Kind::File) && same()? => None,
                Some(Kind::File) => {
                    let size = is.map_or(0, |is| is.size());
                    room = room.checked_sub(size).ok_or_else(|| {
                        let inner = inner.display();
                        format!("{inner}: the changed files together are too large")
                    })?;
                    let content = fs::read(&there).map_err(|err| failed(&inner, err))?;
                    Some(Change::File(content))
                }
                Some(Kind::Link) if was == Some(Kind::Link) && same()? => None,
                Some(Kind::Link) => {
                    let text = fs::read_link(&there).map_err(|err| failed(&inner, err))?;
                    let text = text.into_os_string().into_string().map_err(|text| {
                        format!("{}: the link {text:?} is not UTF-8", inner.display())
                    })?;
                    Some(Change::Link(self.outward_text(text)))
                }
                Some(Kind::Other) => {
                    return Err(format!(
                        "{} is neither a file, a folder nor a link",
                        inner.display()
                    ));
                }
            };
            if let Some(change) = change {
                changes.insert(slash_path(&inner)?, change);
            }
            // The folder around what is gone can be empty now.
            if kind.is_none()
                && let Some(folder) = path.parent()
                && let Some(inner) = counted(folder)
                && is_empty_folder(&after, folder)
            {
                changes.insert(slash_path(&inner)?, Change::EmptyFolder);
            }
        }
        Ok(changes)
    }
}

/// An ADR-015 `$map` with string keys. The `json` macro would copy the values.
pub(super) fn map(entries: impl IntoIterator<Item = (String, Json)>) -> Json {
    let entries = entries.into_iter();
    let entries = entries.map(|(key, value)| Json::Array(vec![Json::String(key), value]));
    Json::Object(Map::from_iter([("$map".to_owned(), entries.collect())]))
}

/// `content` as an ADR-015 `$bytes` value.
pub(super) fn bytes(content: Vec<u8>) -> Json {
    let data = Data::Bytes(content);
    Value { data, native: None }.to_json()
}

/// Whether everything in a folder can be seen, as an error when not.
fn can_enter(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        entry?.metadata()?;
    }
    Ok(())
}

fn remove_regular_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    #[allow(clippy::permissions_set_readonly_false)]
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.is_symlink()
        && meta.permissions().readonly()
    {
        let mut perms = meta.permissions();
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
    fs::remove_file(path)
}

/// A path with `/` between its names on every platform.
fn slash_path(path: &Path) -> Result<String, String> {
    let names = path.iter().map(|name| name.to_str());
    let names: Option<Vec<_>> = names.collect();
    let names = names.ok_or_else(|| format!("the path {path:?} is not UTF-8"))?;
    Ok(names.join("/"))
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
    fn new(run_files: &BTreeMap<PathBuf, PathBuf>, ignored_names: &[String]) -> io::Result<Self> {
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

    /// The run directory for the next scenario, which holds nothing of an earlier one. `copy` is
    /// that of the session, once a scenario needed it. No program of the last scenario may run.
    pub(super) fn next_directory(
        copy: &mut Option<Self>,
        run_files: &BTreeMap<PathBuf, PathBuf>,
        ignored_names: &[String],
    ) -> io::Result<RunDirectory> {
        // Taken out, so that a copy that could not be renewed is not used again.
        let next = match copy.take() {
            None => Self::new(run_files, ignored_names)?,
            Some(mut copy) => {
                copy.renew()?;
                copy
            }
        };
        let inserted = copy.insert(next);
        RunDirectory::copied(inserted.around.join(NAME), inserted.started)
    }

    /// Undo everything that the last scenario did.
    fn renew(&mut self) -> io::Result<()> {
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
        let directory = RunDirectory::copied(link.join(NAME), UNIX_EPOCH).unwrap();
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
