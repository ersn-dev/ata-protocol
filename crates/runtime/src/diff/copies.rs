//! Copies of the project folder for `ata diff`, so that no run sees what another one left. What a
//! run changed is compared and put back, which costs less than a new copy.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File, Permissions},
    io::{self, Read as _},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use ata_host::{copy_file, free_space};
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
/// A file in such a folder that stays locked as long as its ATA runs.
const LOCK: &str = "ata-diff.lock";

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
    /// What was in the project folder at the start.
    project: Stamps,
    /// How much one copy holds.
    size: u64,
    /// Paths from the project folder whose changes do not count.
    ignored: Vec<PathBuf>,
    /// How some files are shown for the comparison.
    readers: Vec<Reader>,
    /// What the readers show of files as they are in the project, as a digest. `None` when the
    /// command failed.
    seen: Mutex<BTreeMap<PathBuf, Option<String>>>,
    free: Mutex<Vec<ProjectCopy>>,
    made: usize,
    /// How long it took to make the first copy.
    pub(super) effort: Duration,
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
        let mut root = Root::new(&env::temp_dir())?;
        // Before the project is read: they may be in it.
        root.remove_abandoned();
        let project = stamps(original, &root.path)
            .map_err(|err| invalid(format!("the project folder could not be read: {err}")))?;
        let files = project.values().filter(|stamp| stamp.kind == Kind::File);
        let size = files.map(Stamp::size).sum::<u64>();
        let has_room = |root: &Root| free_space(&root.path).is_none_or(|free| size + SPARE <= free);
        if !has_room(&root) {
            // The temporary folder is often in memory, and the cache of the user on the disk.
            let first = root.path.parent().unwrap_or(&root.path).to_owned();
            let cache = cache_folder().filter(|cache| !cache.starts_with(original));
            let other = cache.and_then(|cache| Root::new(&cache).ok());
            root = other.filter(has_room).ok_or_else(|| {
                invalid(format!(
                    "the programs run in a copy of the project folder, but its {} MB have no room in {}; set TMPDIR to a folder with more room, or name a smaller folder with --project",
                    size.div_ceil(1 << 20),
                    first.display(),
                ))
            })?;
            root.remove_abandoned();
        }
        let mut copies = Self {
            original: original.to_owned(),
            name: original
                .file_name()
                .unwrap_or("project".as_ref())
                .to_owned(),
            project,
            size,
            ignored,
            readers,
            seen: Mutex::default(),
            free: Mutex::default(),
            made: 1,
            effort: Duration::ZERO,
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
        let now = stamps(&self.original, &self.root.path).unwrap_or_default();
        let paths: BTreeSet<_> = self.project.keys().chain(now.keys()).collect();
        let changed = paths
            .into_iter()
            .filter(|path| self.project.get(*path) != now.get(*path) && !is_ignored(path));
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
fn inside(original: &Path, path: &Path) -> Option<PathBuf> {
    let path = path.strip_prefix(original).unwrap_or(path);
    let parts = path.components().filter(|part| *part != Component::CurDir);
    let path: PathBuf = parts.collect();
    let is_inside = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    (is_inside && path.components().next().is_some()).then_some(path)
}

/// Whether a relative path leads out of the folder it starts from.
pub(super) fn leaves(path: &Path) -> bool {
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

/// What tells whether something was changed, by path.
type Stamps = BTreeMap<PathBuf, Stamp>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    kind: Kind,
    permissions: Permissions,
    /// The number of the file, where the system has one.
    file: u64,
    /// Size and times. A folder has none: they change with what is in it, which has its own.
    written: Option<(u64, Option<SystemTime>, (i64, i64))>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Folder,
    Link,
    Other,
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        let kind = if metadata.is_symlink() {
            Kind::Link
        } else if metadata.is_dir() {
            Kind::Folder
        } else if metadata.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        // A program can set the other times back, but not this one.
        #[cfg(unix)]
        let (file, changed) = {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.ino(), (metadata.ctime(), metadata.ctime_nsec()))
        };
        #[cfg(not(unix))]
        let (file, changed) = (0, (0, 0));
        Self {
            kind,
            permissions: metadata.permissions(),
            file,
            written: (kind != Kind::Folder).then(|| {
                let modified = metadata.modified().ok();
                (metadata.len(), modified, changed)
            }),
        }
    }

    /// Note that nobody can read it, whoever it belongs to.
    fn lock(&mut self) {
        #[cfg(unix)]
        {
            self.permissions = std::os::unix::fs::PermissionsExt::from_mode(0o0);
        }
    }

    fn size(&self) -> u64 {
        self.written.map_or(0, |(size, ..)| size)
    }
}

/// Everything in `folder`, except folders that hold copies like `root`.
fn stamps(folder: &Path, root: &Path) -> io::Result<Stamps> {
    let mut stamps = Stamps::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(inner) = folders.pop() {
        let there = folder.join(&inner);
        let failed =
            |err: io::Error| io::Error::new(err.kind(), format!("{}: {err}", there.display()));
        let entries = match fs::read_dir(&there) {
            // The programs cannot read it either.
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    && !inner.as_os_str().is_empty() =>
            {
                let stamp: Option<&mut Stamp> = stamps.get_mut(&inner);
                stamp.expect("found before").lock();
                continue;
            }
            entries => entries.map_err(failed)?,
        };
        for entry in entries {
            let entry = entry.map_err(failed)?;
            if holds_copies(&entry.path(), root) {
                continue;
            }
            let path = inner.join(entry.file_name());
            let metadata = match entry.metadata() {
                // Its folder can be listed and not entered.
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => continue,
                metadata => metadata.map_err(failed)?,
            };
            let stamp = Stamp::of(&metadata);
            if stamp.kind == Kind::Folder {
                folders.push(path.clone());
            }
            stamps.insert(path, stamp);
        }
    }
    Ok(stamps)
}

/// A path, and what was and is there.
type Difference = (PathBuf, Option<Stamp>, Option<Stamp>);

/// Where two of them differ, in order of the paths. Goes through both only once: a project can
/// have very many files, and a run changes few of them.
fn differing(before: &Stamps, after: &Stamps) -> Vec<Difference> {
    let (mut before, mut after) = (before.iter().peekable(), after.iter().peekable());
    let mut differing = Vec::new();
    loop {
        let order = match (before.peek(), after.peek()) {
            (None, None) => return differing,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some((one, _)), Some((other, _))) => one.cmp(other),
        };
        let old = before.next_if(|_| order != Ordering::Greater);
        let new = after.next_if(|_| order != Ordering::Less);
        let stamp = |entry: Option<(&PathBuf, &Stamp)>| entry.map(|(_, stamp)| stamp.clone());
        if old != new {
            let path = old.or(new).expect("one of them was there").0;
            differing.push((path.clone(), stamp(old), stamp(new)));
        }
    }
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
        for (path, stamp) in &copies.project {
            self.place(copies, path, stamp)?;
        }
        // Last, because nothing can be put into some of them after that.
        for (path, stamp) in copies.project.iter().rev() {
            if stamp.kind == Kind::Folder {
                fs::set_permissions(self.folder.join(path), stamp.permissions.clone())?;
            }
        }
        self.before = stamps(&self.around, &copies.root.path)?;
        self.ready = true;
        Ok(())
    }

    /// Put what the project has at `path` into the copy.
    fn place(&self, copies: &Copies, path: &Path, stamp: &Stamp) -> io::Result<()> {
        let (from, to) = (copies.original.join(path), self.folder.join(path));
        match stamp.kind {
            Kind::Folder => fs::create_dir(to),
            Kind::File => match copy_file(&from, &to) {
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => locked_file(&to),
                copied => copied,
            },
            Kind::Link => copy_link(&self.target(copies, &from)?, &to),
            // A socket or a pipe is nothing without the process behind it.
            Kind::Other => Ok(()),
        }
        .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", from.display())))
    }

    /// Where the copy of a link leads: into the copy when the link leads into the project.
    fn target(&self, copies: &Copies, link: &Path) -> io::Result<PathBuf> {
        let target = match link.canonicalize() {
            Ok(target) => target,
            // It leads nowhere yet, but a program may write there.
            Err(_) => {
                let target = link.parent().unwrap_or(link).join(fs::read_link(link)?);
                let folder = target
                    .parent()
                    .and_then(|folder| folder.canonicalize().ok());
                match folder.zip(target.file_name()) {
                    Some((folder, name)) => folder.join(name),
                    None => target,
                }
            }
        };
        Ok(match target.strip_prefix(&copies.original) {
            Ok(rest) => self.folder.join(rest),
            Err(_) => target,
        })
    }

    /// Make sure that nothing of an earlier run is left.
    pub(super) fn prepare(&mut self, copies: &Copies) -> Result<(), String> {
        if self.ready {
            return Ok(());
        }
        self.fill(copies)
            .map_err(|err| format!("the project folder could not be copied: {err}"))
    }

    /// What the last run changed. That is then put back, or the next run gets a new copy.
    pub(super) fn changes(&mut self, copies: &Copies) -> io::Result<FileChanges> {
        self.ready = false;
        let after = stamps(&self.around, &copies.root.path)?;
        let differing = differing(&self.before, &after);
        if differing.is_empty() {
            self.ready = true;
            return Ok(FileChanges::new());
        }
        let mut changes = FileChanges::new();
        let mut room = MAX_CAPTURE;
        let mut by_command = BTreeMap::new();
        for (path, before, after) in &differing {
            let (shown, original) = match path.strip_prefix(&copies.name) {
                Ok(path) => (path.to_owned(), copies.original.join(path)),
                Err(_) => (Path::new("..").join(path), copies.around().join(path)),
            };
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
                    by_command.insert(database, (reader, self.before.contains_key(&inner)));
                }
                continue;
            }
            let reader = copies.reader_for(&shown);
            let was = before.as_ref().map(|stamp| stamp.kind);
            let there = self.around.join(path);
            let change = match after.as_ref().map(|stamp| stamp.kind) {
                None => FileChange::Removed,
                Some(Kind::Folder) if was == Some(Kind::Folder) => continue,
                Some(Kind::Folder) => FileChange::Folder,
                Some(Kind::Other) => FileChange::Other,
                Some(Kind::Link) => {
                    let target = fs::read_link(&there)?;
                    if was == Some(Kind::Link)
                        && (fs::read_link(&original)? == target
                            || self.target(copies, &original)? == target)
                    {
                        continue;
                    }
                    FileChange::Link(match target.strip_prefix(&self.around) {
                        Ok(rest) => copies.around().join(rest),
                        Err(_) => target,
                    })
                }
                Some(Kind::File) if was == Some(Kind::File) => {
                    if same_content(&there, &original)? {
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
            self.ready = self.put_back(copies, &differing).unwrap_or(false);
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
        let differing = differing(&self.before, &stamps(&self.around, &copies.root.path)?);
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
        let name = Path::new(&copies.name);
        let kind = |stamp: &Option<Stamp>| stamp.as_ref().map(|stamp| stamp.kind);
        // The whole copy is gone, or a folder was locked or unlocked.
        if differing.iter().any(|(path, before, after)| {
            path == name || kind(before) == Some(Kind::Folder) && kind(before) == kind(after)
        }) {
            return Ok(false);
        }
        let was_written = |before: &Option<Stamp>, after: &Option<Stamp>| {
            let both = before.as_ref().zip(after.as_ref());
            both.is_some_and(|(before, after)| {
                (before.kind, before.file, &before.permissions)
                    == (Kind::File, after.file, &after.permissions)
                    && after.kind == Kind::File
            })
        };
        // Backwards, so that a folder is empty before it goes.
        for (path, before, after) in differing.iter().rev() {
            let there = self.around.join(path);
            match kind(after) {
                None => {}
                Some(Kind::Folder) => fs::remove_dir(there)?,
                Some(_) if was_written(before, after) => {}
                Some(_) => fs::remove_file(there)?,
            }
        }
        let (mut again, mut touched) = (BTreeSet::new(), BTreeSet::new());
        for (path, before, after) in differing {
            let Some(stamp) = before else { continue };
            touched.insert(path.clone());
            let there = self.around.join(path);
            if was_written(before, after) {
                if has_one_name(&there)? {
                    copy_file(&copies.around().join(path), &there)?;
                    continue;
                }
                // The other name may be outside the copy, and would be written as well.
                fs::remove_file(&there)?;
            }
            self.place(copies, path.strip_prefix(name).unwrap_or(path), stamp)?;
            again.insert(path.parent().unwrap_or(path).to_owned());
        }
        for (path, before, _) in differing.iter().rev() {
            if let Some(stamp) = before.as_ref().filter(|stamp| stamp.kind == Kind::Folder) {
                fs::set_permissions(self.around.join(path), stamp.permissions.clone())?;
            }
        }
        for folder in &again {
            touched.extend(self.sort(folder)?);
        }
        for path in touched {
            let stamp = Stamp::of(&fs::symlink_metadata(self.around.join(&path))?);
            self.before.insert(path, stamp);
        }
        Ok(true)
    }

    /// Give what is in `folder` the order it had in a new copy. A file that was made again would
    /// otherwise have another place in the list of its folder, and a program can see that. Returns
    /// what was moved for it.
    fn sort(&self, folder: &Path) -> io::Result<Vec<PathBuf>> {
        let aside = self.around.join("ata-aside");
        fs::create_dir(&aside)?;
        let inner = self.before.range(folder.to_owned()..);
        let inner = inner.take_while(|(path, _)| path.starts_with(folder));
        let paths: Vec<_> = inner
            .filter(|(path, stamp)| path.parent() == Some(folder) && stamp.kind != Kind::Other)
            .map(|(path, _)| path.clone())
            .collect();
        let names: Vec<_> = paths.iter().filter_map(|path| path.file_name()).collect();
        let folder = self.around.join(folder);
        for name in &names {
            fs::rename(folder.join(name), aside.join(name))?;
        }
        for name in &names {
            fs::rename(aside.join(name), folder.join(name))?;
        }
        fs::remove_dir(aside)?;
        Ok(paths)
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
        let find = |bytes: &[u8]| {
            // Few outputs hold a path, and most bytes do not start one.
            let mut from = 0;
            while let Some(start) = bytes[from..].iter().position(|byte| *byte == around[0]) {
                let after = bytes[from + start..].strip_prefix(around);
                // Copy 1 is not copy 10.
                if after.is_some_and(|after| !after.first().is_some_and(u8::is_ascii_digit)) {
                    return Some(from + start);
                }
                from += start + 1;
            }
            None
        };
        let mut rest = &bytes[..];
        let mut result = Vec::new();
        while let Some(start) = find(rest) {
            result.extend_from_slice(&rest[..start]);
            result.extend_from_slice(real);
            rest = &rest[start + around.len()..];
        }
        if rest.len() == bytes.len() {
            return bytes;
        }
        result.extend_from_slice(rest);
        result
    }
}

fn is_database(path: &Path) -> io::Result<bool> {
    let mut start = Vec::new();
    File::open(path)?.take(16).read_to_end(&mut start)?;
    Ok(start == b"SQLite format 3\0")
}

fn same_content(one: &Path, other: &Path) -> io::Result<bool> {
    // The other one is in the project folder, where it may be gone by now.
    let Ok(metadata) = fs::metadata(other) else {
        return Ok(false);
    };
    Ok(fs::metadata(one)?.len() == metadata.len()
        && reader_digest(File::open(one)?)? == reader_digest(File::open(other)?)?)
}

/// A file that the programs cannot read, like the one it stands for.
fn locked_file(path: &Path) -> io::Result<()> {
    let _file = File::create(path)?;
    #[cfg(unix)]
    _file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o0))?;
    Ok(())
}

/// Whether the file at `path` has no other name, under which it could be outside the copy.
fn has_one_name(path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(fs::symlink_metadata(path)?.nlink() == 1)
    }
    #[cfg(not(unix))]
    {
        // The system does not say.
        let _ = path;
        Ok(false)
    }
}

/// Whether `path` is a folder like `root`, of this ATA or of another one.
fn holds_copies(path: &Path, root: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with(PREFIX) && path.parent() == root.parent()
}

/// Where programs of this user keep what they can make again.
fn cache_folder() -> Option<PathBuf> {
    let named = env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
    let folder = named.filter(|path| path.is_absolute());
    let folder = folder.or_else(|| Some(env::home_dir()?.join(".cache")))?;
    fs::create_dir_all(&folder).ok()?;
    folder.canonicalize().ok()
}

/// The temporary folder that holds the copies; removed on drop.
#[derive(Debug)]
struct Root {
    path: PathBuf,
    lock: Option<File>,
}

impl Root {
    fn new(folder: &Path) -> Result<Self, ApiError> {
        let mut root = Self {
            path: private_directory(folder, PREFIX)?,
            lock: None,
        };
        let mut lock = || {
            // It gets its name only once it is locked, so nobody takes this folder for abandoned.
            let unnamed = root.path.join("unnamed");
            let file = File::create(&unnamed)?;
            file.lock()?;
            root.lock = Some(file);
            fs::rename(unnamed, root.path.join(LOCK))
        };
        match lock() {
            Ok(()) => Ok(root),
            Err(err) => Err(invalid(format!("{}: {err}", root.path.display()))),
        }
    }

    /// Remove what an ATA that was killed left behind. What cannot be removed is not in the way.
    fn remove_abandoned(&self) {
        let around = self.path.parent().unwrap_or(&self.path);
        for entry in fs::read_dir(around).into_iter().flatten().flatten() {
            let path = entry.path();
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if !is_folder || !holds_copies(&path, &self.path) {
                continue;
            }
            let lock = path.join(LOCK);
            // Opening a pipe would wait forever.
            let is_file = fs::symlink_metadata(&lock).is_ok_and(|lock| lock.is_file());
            if is_file && File::open(lock).is_ok_and(|lock| lock.try_lock().is_ok()) {
                let _ = remove_root(&path);
            }
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // Windows removes no open file.
        self.lock = None;
        let _ = remove_root(&self.path);
    }
}

/// Remove a folder that holds copies. The lock goes last: without it, what is left when this is
/// interrupted would never be found.
fn remove_root(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_all(&entry.path())?;
        }
    }
    remove_all(root)
}

/// Remove a folder, also when a program locked a part of it. It may be gone already.
fn remove_all(folder: &Path) -> io::Result<()> {
    let removed = match fs::remove_dir_all(folder) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    };
    #[cfg(unix)]
    if removed.is_err() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut folders = vec![folder.to_owned()];
        while let Some(folder) = folders.pop() {
            fs::set_permissions(&folder, Permissions::from_mode(0o700))?;
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    folders.push(entry.path());
                }
            }
        }
        return fs::remove_dir_all(folder);
    }
    removed
}

#[cfg(unix)]
fn copy_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn copy_link(target: &Path, link: &Path) -> io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[cfg(test)]
mod tests {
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
                stamps(&copy.around, &copies.root.path).unwrap(),
                copy.before
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_written_file_is_put_back_but_not_under_another_name() {
        let (_around, project) = project();
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        let second = copies.root.path.join("second");
        copies.lend(|copy| {
            let file = copy.folder.join("data/a.txt");
            fs::write(&file, "result").unwrap();
            assert_eq!(copy.changes(&copies).unwrap().len(), 1);
            assert!(copy.ready);
            assert_eq!(fs::read(&file).unwrap(), b"a");
            assert!(copy.changes(&copies).unwrap().is_empty());

            fs::write(&file, "result").unwrap();
            fs::hard_link(&file, &second).unwrap();
            assert_eq!(copy.changes(&copies).unwrap().len(), 1);
            assert_eq!(fs::read(&file).unwrap(), b"a");
            assert_eq!(fs::read(&second).unwrap(), b"result");
        });
    }

    #[test]
    fn what_was_replaced_or_removed_is_put_back_in_its_place() {
        let (_around, project) = project();
        for name in ["c", "b", "d"] {
            fs::write(project.join("data").join(name), name).unwrap();
        }
        let copies = Copies::new(&project, &[], Vec::new()).unwrap();
        copies.lend(|copy| {
            let data = copy.folder.join("data");
            let list = || -> Vec<_> {
                let entries = fs::read_dir(&data).unwrap();
                entries.map(|entry| entry.unwrap().file_name()).collect()
            };
            let before = list();
            for _ in 0..2 {
                fs::write(data.join("new"), "result").unwrap();
                fs::rename(data.join("new"), data.join("b")).unwrap();
                fs::remove_file(data.join("c")).unwrap();
                fs::remove_dir_all(data.join("deep")).unwrap();
                fs::write(data.join("deep"), "a file now").unwrap();
                assert_eq!(copy.changes(&copies).unwrap().len(), 4);
                assert!(copy.ready);
                assert_eq!(list(), before);
                assert_eq!(fs::read(data.join("b")).unwrap(), b"b");
                assert_eq!(fs::read(data.join("deep/b.txt")).unwrap(), b"b");
                assert!(copy.changes(&copies).unwrap().is_empty());
            }
            fs::remove_dir_all(&copy.folder).unwrap();
            copy.changes(&copies).unwrap();
            assert!(!copy.ready);
            copy.prepare(&copies).unwrap();
            assert_eq!(list(), before);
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
    }

    #[test]
    fn only_what_a_killed_ata_left_is_removed() {
        let new = || Root::new(&env::temp_dir()).unwrap();
        let (running, killed) = (new(), new());
        let mut killed = std::mem::ManuallyDrop::new(killed);
        killed.lock = None;
        // Other tests clean up as well, or hold its lock for the moment in which they start a
        // process.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while killed.path.exists() && std::time::Instant::now() < deadline {
            running.remove_abandoned();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(running.path.exists() && !killed.path.exists());
    }
}
