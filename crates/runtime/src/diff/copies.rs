//! Copies of the project folder for `ata diff`, so that no run sees what another one left. What a
//! run changed is compared and put back, which costs less than a new copy.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read as _, Write as _},
    path::{Component, Path, PathBuf},
    slice,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ata_host::{
    folder::slash_path,
    free_space, portable_path,
    working_copy::{
        self, COARSE_TICK, Difference, Kind, Root, Source, Stamp, Stamps, differing, holds_copies,
        is_unchanged, remove_all, replace_paths,
    },
};
use ata_types::{api::ApiError, json::reader_digest};

use super::{
    IGNORED, MAX_CAPTURE, invalid,
    reader::{Reader, database_of},
};
use crate::workspace::private_directory;

/// How much stays free for what the programs write.
const SPARE: u64 = 32 << 20;
/// How the folders that hold the copies are named in the temporary folder.
const PREFIX: &str = "ata-diff-";

/// What a program did to a file or folder of its copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// A new file.
    Added(Content),
    /// A file of the project that now holds something else.
    Modified(Content),
    /// A new folder.
    Folder,
    /// A new link, or one that leads elsewhere.
    Link(PathBuf),
    /// Something new that is no file, folder or link, such as a socket.
    Other,
    /// It is gone.
    Removed,
}

impl FileChange {
    /// The letter that `git status` has for it.
    pub const fn letter(&self) -> char {
        match self {
            Self::Added(_) | Self::Folder | Self::Link(_) | Self::Other => 'A',
            Self::Modified(_) => 'M',
            Self::Removed => 'D',
        }
    }

    /// What the file holds after the run.
    pub const fn content(&self) -> Option<&Content> {
        match self {
            Self::Added(content) | Self::Modified(content) => Some(content),
            _ => None,
        }
    }
}

/// What a written file holds. Two are equal when their digests are.
#[derive(Debug, Clone)]
pub struct Content {
    /// Digest of the whole content.
    pub digest: String,
    /// Its size in bytes.
    pub size: u64,
    /// The content itself, unless there is too much of it to keep.
    pub bytes: Option<Vec<u8>>,
    /// Whether this is what a `--read-with` command shows of the file and not the file itself.
    pub by_command: bool,
    /// Whether the file is a SQLite database.
    pub is_database: bool,
}

impl PartialEq for Content {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

impl Eq for Content {}

/// What a run changed, by path from the project folder.
pub type FileChanges = BTreeMap<PathBuf, FileChange>;

/// The project folder, and the copies of it that no run uses at the moment.
#[derive(Debug)]
pub(super) struct Copies {
    original: PathBuf,
    /// The name of the project folder, which every copy has as well.
    name: OsString,
    /// The project folder as the copies have it, with what was in it at the start.
    project: Source,
    /// How much one copy holds.
    size: u64,
    /// Paths from the project folder whose changes do not count.
    ignored: Vec<PathBuf>,
    /// How some files are shown for the comparison.
    readers: Vec<Reader>,
    /// What the readers show of files as they are in the project, as a digest. `None` when the
    /// command failed.
    seen: Mutex<BTreeMap<PathBuf, Option<String>>>,
    /// Project-relative paths changed by runs, including `--ignore-file` and `--read-with` files.
    observed_files: Mutex<BTreeSet<String>>,
    free: Mutex<Vec<ProjectCopy>>,
    made: usize,
    /// How long it took to make the first copy.
    pub(super) effort: Duration,
    /// Files modified since this time are hashed to catch same-tick, same-length edits.
    started: SystemTime,
    root: Root,
}

impl Copies {
    /// Read the project at `original` and make the first copy.
    pub(super) fn new(
        original: &Path,
        ignored: &[PathBuf],
        readers: Vec<Reader>,
    ) -> Result<Self, ApiError> {
        let ignored = ignored.iter().map(|path| {
            inside(original, path).ok_or_else(|| {
                invalid(format!(
                    "--ignore-file {}: must be a path inside the project folder",
                    path.display()
                ))
            })
        });
        let ignored = ignored.collect::<Result<_, _>>()?;
        let mut root = new_root(&env::temp_dir())?;
        // Before the project is read: they may be in it.
        root.remove_abandoned();
        let started = SystemTime::now()
            .checked_sub(COARSE_TICK)
            .unwrap_or(UNIX_EPOCH);
        let project = project_stamps(original, &root.path, started)
            .map_err(|err| invalid(format!("the project folder could not be read: {err}")))?;
        let files = project.values().filter(|stamp| stamp.kind == Kind::File);
        let size = files.map(Stamp::size).sum::<u64>();
        let has_room = |root: &Root| free_space(&root.path).is_none_or(|free| size + SPARE <= free);
        if !has_room(&root) {
            // The temporary folder is often in memory, and the cache of the user on the disk.
            let first = root.path.parent().unwrap_or(&root.path).to_owned();
            let cache = cache_folder().filter(|cache| !cache.starts_with(original));
            let other = cache.and_then(|cache| new_root(&cache).ok());
            root = other.filter(has_room).ok_or_else(|| {
                invalid(format!(
                    "the programs run in a copy of the project folder, but its {} MB have no room in {}; set TMPDIR to a folder with more room, or name a smaller folder with --project",
                    size.div_ceil(1 << 20),
                    first.display(),
                ))
            })?;
            root.remove_abandoned();
        }
        let name = original.file_name().unwrap_or("project".as_ref());
        let mut copies = Self {
            original: original.to_owned(),
            name: name.to_owned(),
            project: Source {
                from: original.to_owned(),
                to: name.into(),
                content: project,
            },
            size,
            ignored,
            readers,
            seen: Mutex::default(),
            observed_files: Mutex::default(),
            free: Mutex::default(),
            made: 1,
            effort: Duration::ZERO,
            started,
            root,
        };
        let start = Instant::now();
        let first = ProjectCopy::new(&copies, 0)
            .map_err(|err| invalid(format!("the project folder could not be copied: {err}")))?;
        copies.effort = start.elapsed();
        copies.free = Mutex::new(vec![first]);
        Ok(copies)
    }

    /// Make copies until there are `wanted`, or as many as there is room for. Returns how many
    /// inputs can run at once.
    pub(super) fn provide(&mut self, wanted: usize) -> usize {
        while self.made < wanted {
            // Fewer copies only take longer, and programs on a full disk fail alike.
            let fits = free_space(&self.root.path).is_none_or(|free| free >= self.size * 2 + SPARE);
            let copy = fits.then(|| ProjectCopy::new(self, self.made));
            let Some(Ok(copy)) = copy else {
                let _ = remove_all(&self.root.path.join(self.made.to_string()));
                break;
            };
            self.free.get_mut().expect("no run panics").push(copy);
            self.made += 1;
        }
        wanted.clamp(1, self.made)
    }

    /// Lend a copy to `run`. No more may run at once than [`Copies::provide`] said.
    pub(super) fn lend<T>(&self, run: impl FnOnce(&mut ProjectCopy) -> T) -> T {
        let free = || self.free.lock().expect("no run panics");
        let copy = free().pop();
        let mut copy = copy.expect("one copy for each run at once");
        let result = run(&mut copy);
        free().push(copy);
        result
    }

    /// What was changed in the project folder itself since the start: what counts, and what
    /// `--ignore-file` leaves out.
    pub(super) fn changed_in_project(&self) -> (Vec<String>, Vec<String>) {
        let now = project_stamps(&self.original, &self.root.path, self.started).unwrap_or_default();
        let project = &self.project.content;
        let paths: BTreeSet<_> = project.keys().chain(now.keys()).collect();
        let changed = paths
            .into_iter()
            .filter(|path| project.get(*path) != now.get(*path) && !is_ignored(path));
        let (ignored, counted): (Vec<_>, Vec<_>) = changed.partition(|path| self.ignores(path));
        let names = |paths: Vec<&PathBuf>| {
            let names = paths.into_iter().map(|path| path.to_string_lossy());
            names.map(|name| name.into_owned()).collect()
        };
        (names(counted), names(ignored))
    }

    /// The first reader for the file at `path`. All that are for it count as used.
    fn reader_for(&self, path: &Path) -> Option<&Reader> {
        let mut readers = self.readers.iter().filter(|reader| reader.is_for(path));
        let first = readers.next();
        readers.for_each(drop);
        first
    }

    /// The patterns of readers for which no file was changed.
    pub(super) fn unused_readers(&self) -> Vec<String> {
        self.readers.iter().filter_map(Reader::unused).collect()
    }

    /// Project-relative paths changed by runs, including files skipped by `--ignore-file` or
    /// handled by `--read-with`.
    pub(super) fn observed_files(&self) -> BTreeSet<String> {
        self.observed_files.lock().expect("no run panics").clone()
    }

    fn record_observed(&self, path: &Path) {
        self.observed_files
            .lock()
            .expect("no run panics")
            .insert(slash_path(path));
    }

    /// The folder around the project.
    fn around(&self) -> &Path {
        self.original.parent().unwrap_or(&self.original)
    }

    /// Whether a change at this path from the project folder does not count.
    fn ignores(&self, path: &Path) -> bool {
        is_ignored(path) || self.ignored.iter().any(|ignored| path.starts_with(ignored))
    }
}

/// Whether a path is in one of the folders that tools keep for themselves.
fn is_ignored(path: &Path) -> bool {
    path.iter()
        .any(|part| IGNORED.iter().any(|name| part == *name))
}

/// `path` from the project folder, without `.`; `None` when it is not inside.
pub(crate) fn inside(original: &Path, path: &Path) -> Option<PathBuf> {
    let path = path.strip_prefix(original).unwrap_or(path);
    let parts = path.components().filter(|part| *part != Component::CurDir);
    let path: PathBuf = parts.collect();
    let is_inside = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    (is_inside && path.components().next().is_some()).then_some(path)
}

/// Whether a relative path leads out of the folder it starts from.
pub(crate) fn leaves(path: &Path) -> bool {
    let mut depth = 0;
    path.components().any(|part| {
        match part {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            // Not relative.
            Component::RootDir | Component::Prefix(_) => depth = i32::MAX / 2,
        }
        depth < 0
    })
}

/// What a copy of the project has. ATA's own folder is not part of it: a program could read the
/// recorded results there.
fn project_stamps(project: &Path, root: &Path, hash_since: SystemTime) -> io::Result<Stamps> {
    let state = project.join(".ata");
    let leave_out = |path: &Path| path == state || holds_copies(path, root, PREFIX);
    working_copy::stamps_since(project, leave_out, hash_since)
}

/// Everything in `folder`, except folders that hold copies like `root`.
fn stamps(folder: &Path, root: &Path, hash_since: SystemTime) -> io::Result<Stamps> {
    working_copy::stamps_since(folder, |path| holds_copies(path, root, PREFIX), hash_since)
}

/// Per-input files staged into a [`ProjectCopy`] before a run.
#[derive(Debug)]
pub(super) struct Staged {
    /// Stamps of `around` immediately after staging, used as the baseline for detecting what the
    /// program itself changed.
    stamps: Stamps,
    /// Staged file contents keyed by path relative to `around` (matching `Stamps` keys), used
    /// to detect whether a program modified a staged file on the same coarse mtime tick.
    bytes: BTreeMap<PathBuf, Vec<u8>>,
}

/// One copy of the project, in a folder of its own.
#[derive(Debug)]
pub(super) struct ProjectCopy {
    /// The folder around it. A program may write to `..` as well.
    around: PathBuf,
    /// The copy itself, which has the name of the project.
    pub(super) folder: PathBuf,
    /// What is in `around` before a run.
    before: Stamps,
    /// Whether no program changed it.
    ready: bool,
}

impl ProjectCopy {
    fn new(copies: &Copies, number: usize) -> io::Result<Self> {
        let around = copies.root.path.join(number.to_string());
        let mut copy = Self {
            folder: around.join(&copies.name),
            around,
            before: Stamps::new(),
            ready: false,
        };
        copy.fill(copies)?;
        Ok(copy)
    }

    /// Make the whole copy anew, at the same path.
    fn fill(&mut self, copies: &Copies) -> io::Result<()> {
        remove_all(&self.around)?;
        fs::create_dir_all(&self.folder)?;
        self.before = working_copy::fill_since(
            &self.around,
            slice::from_ref(&copies.project),
            copies.started,
        )?;
        self.ready = true;
        Ok(())
    }

    /// Make sure that nothing of an earlier run is left.
    pub(super) fn prepare(&mut self, copies: &Copies) -> Result<(), String> {
        if self.ready {
            return Ok(());
        }
        self.fill(copies)
            .map_err(|err| format!("the project folder could not be copied: {err}"))
    }

    /// Stage per-input `files` into this copy before launching a program. Returns `None` when
    /// `files` is empty.
    pub(super) fn stage_files(
        &mut self,
        copies: &Copies,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Option<Staged>, String> {
        if files.is_empty() {
            return Ok(None);
        }
        let failed = |rel: &Path, err: io::Error| format!("input file {}: {err}", slash_path(rel));
        let root_meta = fs::metadata(&self.folder).map_err(|err| failed(Path::new("."), err))?;
        if !root_meta.is_dir() {
            return Err("project copy folder is not a directory".into());
        }
        let mut resolved = Vec::with_capacity(files.len());
        for (rel_str, content) in files {
            let rel = portable_path(rel_str)
                .map_err(|err| format!("input file {rel_str:?} is invalid: {err}"))?;
            if is_ignored(&rel) {
                return Err(format!(
                    "input file {rel_str:?}: cannot stage into an ignored folder"
                ));
            }
            resolved.push((rel, content));
        }
        // Pre-validate every parent component and target before touching disk so a symlink or
        // collision fails without partial writes or escaping the copy.
        for (rel, _) in &resolved {
            let mut cur = self.folder.clone();
            let mut rel_dir = PathBuf::new();
            if let Some(parent) = rel.parent() {
                for component in parent.components() {
                    cur.push(component);
                    rel_dir.push(component);
                    match fs::symlink_metadata(&cur) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                        Ok(meta) if meta.is_symlink() => {
                            return Err(format!(
                                "input file {}: parent {} is a symlink",
                                slash_path(rel),
                                slash_path(&rel_dir),
                            ));
                        }
                        Ok(meta) if meta.is_dir() => {}
                        Ok(_) => {
                            return Err(format!(
                                "input file {}: parent {} is not a directory",
                                slash_path(rel),
                                slash_path(&rel_dir),
                            ));
                        }
                        Err(err) => return Err(failed(rel, err)),
                    }
                }
            }
            let dest = self.folder.join(rel);
            match fs::symlink_metadata(&dest) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(meta) if meta.is_symlink() => {
                    return Err(format!(
                        "input file {} cannot write through a symlink",
                        slash_path(rel),
                    ));
                }
                Ok(meta) if meta.is_dir() => {
                    return Err(format!(
                        "input file {} collides with a directory",
                        slash_path(rel),
                    ));
                }
                Ok(meta) if meta.is_file() => {}
                Ok(_) => {
                    return Err(format!(
                        "input file {} collides with a non-regular file",
                        slash_path(rel),
                    ));
                }
                Err(err) => return Err(failed(rel, err)),
            }
        }
        self.ready = false;
        let mut bytes_by_key = BTreeMap::new();
        for (rel, content) in resolved {
            let mut cur = self.folder.clone();
            let mut rel_dir = PathBuf::new();
            if let Some(parent) = rel.parent() {
                for component in parent.components() {
                    cur.push(component);
                    rel_dir.push(component);
                    match fs::symlink_metadata(&cur) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            fs::create_dir(&cur).map_err(|err| failed(&rel, err))?;
                        }
                        Ok(meta) if meta.is_dir() && !meta.is_symlink() => {}
                        Ok(meta) if meta.is_symlink() => {
                            return Err(format!(
                                "input file {}: parent {} is a symlink",
                                slash_path(&rel),
                                slash_path(&rel_dir),
                            ));
                        }
                        Ok(_) => {
                            return Err(format!(
                                "input file {}: parent {} is not a directory",
                                slash_path(&rel),
                                slash_path(&rel_dir),
                            ));
                        }
                        Err(err) => return Err(failed(&rel, err)),
                    }
                }
            }
            let dest = self.folder.join(&rel);
            match fs::symlink_metadata(&dest) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(meta) if meta.is_file() && !meta.is_symlink() => {
                    remove_regular_file(&dest).map_err(|err| failed(&rel, err))?;
                }
                Ok(meta) if meta.is_symlink() => {
                    return Err(format!(
                        "input file {} cannot write through a symlink",
                        slash_path(&rel),
                    ));
                }
                Ok(meta) if meta.is_dir() => {
                    return Err(format!(
                        "input file {} collides with a directory",
                        slash_path(&rel),
                    ));
                }
                Ok(_) => {
                    return Err(format!(
                        "input file {} collides with a non-regular file",
                        slash_path(&rel),
                    ));
                }
                Err(err) => return Err(failed(&rel, err)),
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
                .map_err(|err| failed(&rel, err))?;
            file.write_all(content).map_err(|err| failed(&rel, err))?;
            file.flush().map_err(|err| failed(&rel, err))?;
            bytes_by_key.insert(Path::new(&copies.name).join(&rel), content.clone());
        }
        let staged_stamps = stamps(&self.around, &copies.root.path, copies.started)
            .map_err(|err| format!("could not scan staged input files: {err}"))?;
        Ok(Some(Staged {
            stamps: staged_stamps,
            bytes: bytes_by_key,
        }))
    }

    /// What the last run changed. That is then put back, or the next run gets a new copy.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn changes(&mut self, copies: &Copies) -> io::Result<FileChanges> {
        self.changes_with(copies, true, None)
    }

    /// What the last run changed; records project-relative changed file paths when
    /// `record_observed` is true (including `--ignore-file` and `--read-with` matches).
    /// Untouched `staged` per-input files are excluded from the reported changes and cleaned up
    /// when restoring the copy to the clean project state.
    pub(super) fn changes_with(
        &mut self,
        copies: &Copies,
        record_observed: bool,
        staged: Option<&Staged>,
    ) -> io::Result<FileChanges> {
        self.ready = false;
        let after_stamps = stamps(&self.around, &copies.root.path, copies.started)?;
        let baseline = staged.map_or(&self.before, |s| &s.stamps);
        let run_diff = differing(baseline, &after_stamps);
        if run_diff.is_empty() {
            if staged.is_some() {
                let restore = differing(&self.before, &after_stamps);
                self.ready = self.put_back(copies, &restore).unwrap_or(false);
            } else {
                self.ready = true;
            }
            return Ok(FileChanges::new());
        }
        let mut changes = FileChanges::new();
        let mut room = MAX_CAPTURE;
        let mut by_command = BTreeMap::new();
        for (path, before, after) in &run_diff {
            let inside_project = path.strip_prefix(&copies.name).ok();
            let shown = match inside_project {
                Some(path) => path.to_owned(),
                None => Path::new("..").join(path),
            };
            let was = before.as_ref().map(|stamp| stamp.kind);
            let now = after.as_ref().map(|stamp| stamp.kind);
            let same = || -> io::Result<bool> {
                if let Some(expected) = staged.and_then(|s| s.bytes.get(path)) {
                    return Ok(fs::read(self.around.join(path))? == *expected);
                }
                is_unchanged(&self.around, slice::from_ref(&copies.project), path)
            };
            if record_observed
                && let Some(rel) = inside_project
                && !is_ignored(rel)
            {
                let has_child = |stamps: &Stamps| {
                    stamps
                        .keys()
                        .any(|other| other != path && other.starts_with(path))
                };
                let is_changed_entry = match now {
                    Some(Kind::File) | Some(Kind::Link) => was != now || !same()?,
                    Some(Kind::Folder) => was != Some(Kind::Folder) && !has_child(&after_stamps),
                    Some(Kind::Other) => true,
                    None => was != Some(Kind::Folder) || !has_child(baseline),
                };
                if is_changed_entry {
                    copies.record_observed(rel);
                }
            }
            if copies.ignores(&shown) {
                continue;
            }
            // What is in the files beside a database belongs to it, also when one of them is gone.
            if let Some(database) = database_of(&shown)
                && let inner = Path::new(&copies.name).join(&database)
                && self.around.join(&inner).is_file()
                && let Some(reader) = copies.reader_for(&database)
            {
                if !copies.ignores(&database) {
                    by_command.insert(database, (reader, baseline.contains_key(&inner)));
                }
                continue;
            }
            let reader = copies.reader_for(&shown);
            let there = self.around.join(path);
            let change = match now {
                None => FileChange::Removed,
                Some(Kind::Folder) if was == Some(Kind::Folder) => continue,
                Some(Kind::Folder) => FileChange::Folder,
                Some(Kind::Other) => FileChange::Other,
                Some(Kind::Link) => {
                    if was == Some(Kind::Link) && same()? {
                        continue;
                    }
                    let target = fs::read_link(&there)?;
                    FileChange::Link(match target.strip_prefix(&self.around) {
                        Ok(rest) => copies.around().join(rest),
                        Err(_) => target,
                    })
                }
                Some(Kind::File) if was == Some(Kind::File) => {
                    if same()? {
                        continue;
                    }
                    if let Some(reader) = reader {
                        by_command.insert(shown, (reader, true));
                        continue;
                    }
                    FileChange::Modified(self.content(copies, &there, &mut room)?)
                }
                Some(Kind::File) => {
                    if let Some(reader) = reader {
                        by_command.insert(shown, (reader, false));
                        continue;
                    }
                    FileChange::Added(self.content(copies, &there, &mut room)?)
                }
            };
            changes.insert(shown, change);
        }
        if by_command.is_empty() {
            let restore = if staged.is_some() {
                differing(&self.before, &after_stamps)
            } else {
                run_diff
            };
            self.ready = self.put_back(copies, &restore).unwrap_or(false);
            return Ok(changes);
        }
        // Last, because a command may change files as well: one for a database can leave others.
        for (path, (reader, was_there)) in &by_command {
            let shown = reader.read(copies, self, path).map_err(io::Error::other)?;
            let fits = shown.len() <= room;
            if fits {
                room -= shown.len();
            }
            let content = Content {
                digest: reader_digest(&shown[..])?,
                size: shown.len() as u64,
                bytes: fits.then_some(shown),
                by_command: true,
                is_database: false,
            };
            let change = match was_there {
                true => FileChange::Modified(content),
                false => FileChange::Added(content),
            };
            changes.insert(path.clone(), change);
        }
        self.scan_and_put_back(copies)?;
        by_command.retain(|_, (_, was_there)| *was_there);
        self.read_in_project(copies, &by_command)?;
        // Other bytes that show the same are no change.
        let seen = copies.seen.lock().expect("no run panics");
        for path in by_command.keys() {
            let content = changes.get(path).and_then(FileChange::content);
            let digest = content.map(|content| &content.digest);
            if digest.is_some() && digest == seen.get(path).and_then(Option::as_ref) {
                changes.remove(path);
            }
        }
        Ok(changes)
    }

    fn scan_and_put_back(&mut self, copies: &Copies) -> io::Result<()> {
        self.ready = false;
        let differing = differing(
            &self.before,
            &stamps(&self.around, &copies.root.path, copies.started)?,
        );
        self.ready = self.put_back(copies, &differing).unwrap_or(false);
        Ok(())
    }

    /// See to it that `copies` knows what the commands show of `files` as they are in the project.
    fn read_in_project(
        &mut self,
        copies: &Copies,
        files: &BTreeMap<PathBuf, (&Reader, bool)>,
    ) -> io::Result<()> {
        let seen = || copies.seen.lock().expect("no run panics");
        let mut unseen: Vec<_> = files.iter().collect();
        unseen.retain(|(path, _)| !seen().contains_key(*path));
        if unseen.is_empty() {
            return Ok(());
        }
        self.prepare(copies).map_err(io::Error::other)?;
        for (path, (reader, _)) in unseen {
            let shown = reader.read(copies, self, path).ok();
            let digest = shown.map(|shown| reader_digest(&shown[..])).transpose()?;
            seen().insert(path.clone(), digest);
        }
        self.scan_and_put_back(copies)
    }

    /// Make the copy what it was before the run. Returns false when only a new one is.
    fn put_back(&mut self, copies: &Copies, differing: &[Difference]) -> io::Result<bool> {
        let sources = slice::from_ref(&copies.project);
        working_copy::put_back_since(
            &self.around,
            sources,
            &mut self.before,
            differing,
            Some(copies.started),
        )
    }

    /// What the file at `path` holds; kept only while there is `room`.
    fn content(&self, copies: &Copies, path: &Path, room: &mut usize) -> io::Result<Content> {
        let size = fs::metadata(path)?.len();
        if size > MAX_CAPTURE as u64 {
            return Ok(Content {
                digest: reader_digest(File::open(path)?)?,
                size,
                bytes: None,
                by_command: false,
                is_database: is_database(path)?,
            });
        }
        let bytes = self.outward(copies, fs::read(path)?);
        let fits = bytes.len() <= *room;
        if fits {
            *room -= bytes.len();
        }
        Ok(Content {
            digest: reader_digest(&bytes[..])?,
            size: bytes.len() as u64,
            bytes: fits.then_some(bytes),
            by_command: false,
            is_database: is_database(path)?,
        })
    }

    /// Where an executable of the project is in this copy; any other stays where it is.
    pub(super) fn executable(&self, copies: &Copies, path: &Path) -> PathBuf {
        match path.strip_prefix(&copies.original) {
            Ok(rest) if !leaves(rest) => self.folder.join(rest),
            _ => path.to_owned(),
        }
    }

    /// `bytes` with the project folder, or the one around it, where they name this copy: which
    /// copy a program ran in is not what it did.
    pub(super) fn outward(&self, copies: &Copies, bytes: Vec<u8>) -> Vec<u8> {
        let around = self.around.as_os_str().as_encoded_bytes();
        let real = copies.around().as_os_str().as_encoded_bytes();
        // `/` already ends with what comes next.
        let real = real.strip_suffix(b"/").unwrap_or(real);
        replace_paths(bytes, &[around], real, |after| {
            // Copy 1 is not copy 10.
            after.first().is_some_and(u8::is_ascii_digit)
        })
    }
}

fn remove_regular_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            #[cfg(windows)]
            {
                let mut perms = fs::symlink_metadata(path)?.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    fs::set_permissions(path, perms)?;
                    return fs::remove_file(path);
                }
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

fn is_database(path: &Path) -> io::Result<bool> {
    let mut start = Vec::new();
    File::open(path)?.take(16).read_to_end(&mut start)?;
    Ok(start == b"SQLite format 3\0")
}

/// Where programs of this user keep what they can make again.
fn cache_folder() -> Option<PathBuf> {
    let named = env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
    let folder = named.filter(|path| path.is_absolute());
    let folder = folder.or_else(|| Some(env::home_dir()?.join(".cache")))?;
    fs::create_dir_all(&folder).ok()?;
    folder.canonicalize().ok()
}

/// A new folder in `folder` that holds the copies.
fn new_root(folder: &Path) -> Result<Root, ApiError> {
    let path = private_directory(folder, PREFIX)?;
    let shown = path.display().to_string();
    Root::new(path, PREFIX).map_err(|err| invalid(format!("{shown}: {err}")))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;

    use super::*;

    /// A project with a file in a folder.
    fn project() -> (tempfile::TempDir, PathBuf) {
        let around = tempfile::tempdir().unwrap();
        let project = around.path().canonicalize().unwrap().join("project");
        fs::create_dir_all(project.join("data/deep")).unwrap();
        fs::write(project.join("data/a.txt"), "a").unwrap();
        fs::write(project.join("data/deep/b.txt"), "b").unwrap();
        (around, project)
    }

    fn content(text: &str) -> Content {
        Content {
            digest: reader_digest(text.as_bytes()).unwrap(),
            size: text.len() as u64,
            bytes: None,
            by_command: false,
            is_database: false,
        }
    }

    #[test]
    fn a_run_shows_what_it_changed_and_the_next_one_starts_anew() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &["./log".into()], Vec::new()).unwrap();
        copies.lend(|copy| {
            let folder = copy.folder.clone();
            let at = |path: &str| folder.join(path);
            assert_eq!(folder.file_name(), project.file_name());
            for _ in 0..2 {
                fs::write(at("data/a.txt"), "changed").unwrap();
                fs::remove_dir_all(at("data/deep")).unwrap();
                fs::write(at("data/deep"), "a file now").unwrap();
                fs::create_dir(at("new")).unwrap();
                fs::write(at("new/c.txt"), folder.to_str().unwrap()).unwrap();
                fs::write(at("log"), "ignored").unwrap();
                fs::create_dir(at("__pycache__")).unwrap();
                fs::write(at("../beside.txt"), "x").unwrap();
                let changes = copy.changes(&copies).unwrap();
                let expected: FileChanges = [
                    ("../beside.txt", FileChange::Added(content("x"))),
                    ("data/a.txt", FileChange::Modified(content("changed"))),
                    ("data/deep", FileChange::Added(content("a file now"))),
                    ("data/deep/b.txt", FileChange::Removed),
                    ("new", FileChange::Folder),
                    // It names the project and not the copy.
                    (
                        "new/c.txt",
                        FileChange::Added(content(project.to_str().unwrap())),
                    ),
                ]
                .map(|(path, change)| (path.into(), change))
                .into();
                assert_eq!(changes, expected);
                copy.prepare(&copies).unwrap();
                assert!(copy.changes(&copies).unwrap().is_empty());
            }
        });
        assert!(copies.changed_in_project().0.is_empty());
        let root = copies.root.path.clone();
        drop(copies);
        assert!(!root.exists());
    }

    #[test]
    fn a_copy_is_used_again_until_something_changes() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let file = copy.folder.join("data/a.txt");
            let modified = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
            assert_eq!(modified(&file), modified(&project.join("data/a.txt")));
            fs::read(&file).unwrap();
            assert!(copy.changes(&copies).unwrap().is_empty());
            assert!(copy.ready);
            // The same content is no change, but a program can see the new time.
            fs::write(&file, "a").unwrap();
            assert!(copy.changes(&copies).unwrap().is_empty());
            copy.prepare(&copies).unwrap();
            assert_eq!(modified(&file), modified(&project.join("data/a.txt")));
        });
    }

    #[test]
    fn what_was_only_added_is_removed_from_the_copy() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &["log".into()], Vec::new()).unwrap();
        copies.lend(|copy| {
            fs::create_dir_all(copy.folder.join("data/out/deep")).unwrap();
            fs::write(copy.folder.join("data/out/deep/x"), "x").unwrap();
            // Also what does not count.
            fs::write(copy.folder.join("log"), "x").unwrap();
            fs::write(copy.around.join("beside"), "x").unwrap();
            assert_eq!(copy.changes(&copies).unwrap().len(), 4);
            assert!(copy.ready);
            assert_eq!(
                stamps(&copy.around, &copies.root.path, copies.started).unwrap(),
                copy.before
            );
        });
    }

    #[test]
    fn a_copy_that_is_gone_is_made_anew() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            fs::remove_dir_all(&copy.folder).unwrap();
            copy.changes(&copies).unwrap();
            assert!(!copy.ready);
            copy.prepare(&copies).unwrap();
            assert_eq!(fs::read(copy.folder.join("data/deep/b.txt")).unwrap(), b"b");
            assert!(copy.changes(&copies).unwrap().is_empty());
        });
    }

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_read_is_no_reason_to_stop() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_around, project) = project();
        for path in ["data/a.txt", "data/deep"] {
            fs::set_permissions(project.join(path), Permissions::from_mode(0o0)).unwrap();
        }
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            assert!(copy.changes(&copies).unwrap().is_empty());
            let read = fs::read(copy.folder.join("data/a.txt"));
            assert_eq!(read.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert!(fs::read_dir(copy.folder.join("data/deep")).is_err());
        });
        assert!(copies.changed_in_project().0.is_empty());
        fs::set_permissions(project.join("data/deep"), Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_change_of_the_project_itself_is_named() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &["log".into()], Vec::new()).unwrap();
        fs::write(project.join("data/a.txt"), "changed").unwrap();
        fs::write(project.join("log"), "x").unwrap();
        fs::remove_file(project.join("data/deep/b.txt")).unwrap();
        fs::create_dir(project.join(".git")).unwrap();
        fs::write(project.join(".git/x"), "").unwrap();
        let expected = [Path::new("data").join("a.txt"), "data/deep/b.txt".into()];
        let (named, ignored) = copies.changed_in_project();
        assert_eq!(ignored, ["log"]);
        let named: Vec<_> = named.iter().map(PathBuf::from).collect();
        assert_eq!(named, expected);
    }

    #[test]
    fn the_state_of_ata_is_not_copied_and_its_changes_do_not_count() {
        let (_around, project) = project();
        fs::create_dir(project.join(".ata")).unwrap();
        fs::write(project.join(".ata/log.jsonl"), "").unwrap();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let state = copy.folder.join(".ata");
            assert!(!state.exists());
            fs::create_dir(&state).unwrap();
            fs::write(state.join("x"), "x").unwrap();
            assert!(copy.changes(&copies).unwrap().is_empty());
            copy.prepare(&copies).unwrap();
            assert!(!state.exists());
        });
        fs::write(project.join(".ata/log.jsonl"), "changed").unwrap();
        let (named, ignored) = copies.changed_in_project();
        assert!(named.is_empty() && ignored.is_empty());
    }

    #[test]
    fn a_path_of_the_copy_is_shown_as_that_of_the_project() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let shown = |path: &Path| {
                let (path, around) = (path.to_str().unwrap(), path.parent().unwrap());
                let around = around.to_str().unwrap();
                [b"\xff", path.as_bytes(), b". ", around.as_bytes(), b"\n"].concat()
            };
            let bytes = shown(&copy.folder);
            assert_eq!(copy.outward(&copies, bytes), shown(&project));
            assert_eq!(copy.outward(&copies, b"/tmp/".to_vec()), b"/tmp/");
        });
    }

    #[test]
    fn only_paths_inside_can_be_ignored() {
        let (_around, project) = project();
        for path in ["..", ".", "../x", "/"] {
            assert!(
                Copies::new(&project, &[path.into()], Vec::new()).is_err(),
                "{path}"
            );
        }
        assert!(
            Copies::new(
                &project,
                &[project.join("data"), "later".into()],
                Vec::new()
            )
            .is_ok()
        );
        for (path, expected) in [
            ("a/../..", true),
            ("../a", true),
            ("a/..", false),
            ("/..", false),
            ("", false),
        ] {
            assert_eq!(leaves(Path::new(path)), expected, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_lead_into_the_copy_or_to_what_is_outside() {
        use std::os::unix::fs::symlink;
        let (around, project) = project();
        fs::write(around.path().join("outside.txt"), "outside").unwrap();
        symlink("../outside.txt", project.join("out")).unwrap();
        symlink(project.join("data"), project.join("in")).unwrap();
        symlink(project.join("later"), project.join("dangling")).unwrap();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let at = |path: &str| copy.folder.join(path);
            assert_eq!(fs::read_to_string(at("out")).unwrap(), "outside");
            fs::write(at("in/a.txt"), "changed").unwrap();
            fs::write(at("dangling"), "new").unwrap();
            fs::remove_file(at("in")).unwrap();
            // The same link made again is no change.
            fs::remove_file(at("out")).unwrap();
            symlink("../outside.txt", at("out")).unwrap();
            let expected = [
                ("data/a.txt", FileChange::Modified(content("changed"))),
                ("in", FileChange::Removed),
                ("later", FileChange::Added(content("new"))),
            ];
            let expected = expected.map(|(path, change)| (path.into(), change));
            assert_eq!(copy.changes(&copies).unwrap(), expected.into());
        });
        assert!(copies.changed_in_project().0.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_locked_folder_is_copied_and_removed() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_around, project) = project();
        let locked = |folder: &Path| {
            let deep = folder.join("data/deep");
            fs::set_permissions(deep, Permissions::from_mode(0o500)).unwrap();
        };
        locked(&project);
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let deep = fs::metadata(copy.folder.join("data/deep")).unwrap();
            assert_eq!(deep.permissions().mode() & 0o777, 0o500);
            fs::write(copy.folder.join("new"), "x").unwrap();
            assert_eq!(copy.changes(&copies).unwrap().len(), 1);
            copy.prepare(&copies).unwrap();
            assert!(!copy.folder.join("new").exists());
        });
        let root = copies.root.path.clone();
        drop(copies);
        assert!(!root.exists());
        fs::set_permissions(project.join("data/deep"), Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn observed_files_records_ignored_files_without_builtin_ignores_or_parent_dirs() {
        let (_around, project) = project();
        let copies =
            Copies::new(&project, &["logs".into(), "skip.log".into()], Vec::new()).unwrap();
        copies.lend(|copy| {
            let at = |path: &str| copy.folder.join(path);
            fs::create_dir_all(at("logs/sub")).unwrap();
            fs::write(at("logs/sub/run.log"), "1").unwrap();
            fs::write(at("skip.log"), "2").unwrap();
            fs::write(at("counted.txt"), "3").unwrap();
            fs::create_dir(at("__pycache__")).unwrap();
            fs::write(at("__pycache__/a.pyc"), "4").unwrap();
            fs::write(at("../outside.txt"), "5").unwrap();
            let changes = copy.changes(&copies).unwrap();
            assert!(!changes.contains_key(Path::new("skip.log")));
            assert!(!changes.contains_key(Path::new("logs/sub/run.log")));
            assert!(changes.contains_key(Path::new("counted.txt")));
        });
        let expected: BTreeSet<String> = ["counted.txt", "logs/sub/run.log", "skip.log"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(copies.observed_files(), expected);
    }

    #[test]
    fn staged_input_files_are_hidden_when_untouched_reported_when_modified_and_restored() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let staged_files: BTreeMap<String, Vec<u8>> = [
                ("inputs/rules.txt".into(), b"allow 10\n".to_vec()),
                ("data/a.txt".into(), b"overwritten\n".to_vec()),
            ]
            .into();

            // 1. Untouched staged files: no FileChanges, no observed_files, cleanly restored.
            copy.prepare(&copies).unwrap();
            let staged = copy.stage_files(&copies, &staged_files).unwrap();
            assert_eq!(
                fs::read(copy.folder.join("inputs/rules.txt")).unwrap(),
                b"allow 10\n"
            );
            assert_eq!(
                fs::read(copy.folder.join("data/a.txt")).unwrap(),
                b"overwritten\n"
            );
            let changes = copy.changes_with(&copies, true, staged.as_ref()).unwrap();
            assert!(changes.is_empty(), "{changes:?}");
            assert!(copies.observed_files().is_empty());
            copy.prepare(&copies).unwrap();
            assert!(!copy.folder.join("inputs/rules.txt").exists());
            assert_eq!(fs::read(copy.folder.join("data/a.txt")).unwrap(), b"a");

            // 2. Program modifies one staged file, removes another, and creates a sibling.
            let staged = copy.stage_files(&copies, &staged_files).unwrap();
            fs::write(copy.folder.join("inputs/rules.txt"), "edited\n").unwrap();
            fs::write(copy.folder.join("inputs/out.txt"), "new\n").unwrap();
            fs::remove_file(copy.folder.join("data/a.txt")).unwrap();
            let changes = copy.changes_with(&copies, true, staged.as_ref()).unwrap();
            assert_eq!(
                changes.get(Path::new("inputs/rules.txt")),
                Some(&FileChange::Modified(content("edited\n")))
            );
            assert_eq!(
                changes.get(Path::new("inputs/out.txt")),
                Some(&FileChange::Added(content("new\n")))
            );
            assert_eq!(
                changes.get(Path::new("data/a.txt")),
                Some(&FileChange::Removed)
            );
            // Parent dir created by staging is not reported as added.
            assert!(!changes.contains_key(Path::new("inputs")));
            // Restored cleanly for the next run.
            copy.prepare(&copies).unwrap();
            assert!(!copy.folder.join("inputs").exists());
            assert_eq!(fs::read(copy.folder.join("data/a.txt")).unwrap(), b"a");
        });
    }

    #[cfg(unix)]
    #[test]
    fn stage_files_rejects_symlinked_directory_and_never_writes_outside_copy() {
        use std::os::unix::fs::symlink;

        let (around, project) = project();
        let outside = around.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, project.join("escape")).unwrap();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let files: BTreeMap<String, Vec<u8>> =
                [("escape/pwned.txt".into(), b"nope".to_vec())].into();
            let err = copy.stage_files(&copies, &files).unwrap_err();
            assert!(err.contains("is a symlink"), "{err}");
            assert!(!outside.join("pwned.txt").exists());
        });
    }
}
