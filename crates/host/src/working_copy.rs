//! A folder with copies of files that programs run in: made once, and put back after each run.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Permissions},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use ata_types::json::reader_digest;

use crate::copy_file;

/// Longer than the coarsest file time in use: two changes within one tick can look the same.
pub const COARSE_TICK: Duration = Duration::from_secs(3);

/// A file or folder that a copy is made of.
#[derive(Debug)]
pub struct Source {
    /// The file or folder itself, with every link on its path resolved.
    pub from: PathBuf,
    /// Its path in the copy. No other source has the same path, or one inside it.
    pub to: PathBuf,
    /// What is in it, by path from it. An entry with the empty path is the file or folder itself.
    pub content: Stamps,
}

impl Source {
    /// Read what is at `from`, without the entries for which `leave_out` holds.
    pub fn read(from: PathBuf, to: PathBuf, leave_out: impl Fn(&Path) -> bool) -> io::Result<Self> {
        let metadata = fs::metadata(&from)?;
        let mut content = if metadata.is_dir() {
            stamps(&from, leave_out)?
        } else {
            Stamps::new()
        };
        content.insert(PathBuf::new(), Stamp::of(&from, &metadata, None));
        Ok(Self { from, to, content })
    }
}

/// What tells whether something was changed, by path.
pub type Stamps = BTreeMap<PathBuf, Stamp>;

/// What tells whether one file or folder was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    /// What it is.
    pub kind: Kind,
    permissions: Permissions,
    /// The number of the file, where the system has one.
    file: u64,
    /// Size and times. A folder has none: they change with what is in it, which has its own.
    written: Option<(u64, Option<SystemTime>, (i64, i64))>,
    /// Target of a symbolic link, so same-length or same-tick replacements are detected.
    link: Option<PathBuf>,
    /// Content digest of a file modified since `hash_since`, for coarse-clock isolation.
    content: Option<String>,
}

/// What a path leads to. A link is not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A regular file.
    File,
    /// A folder.
    Folder,
    /// A symbolic link.
    Link,
    /// Anything else, such as a socket.
    Other,
}

impl Stamp {
    fn of(path: &Path, metadata: &fs::Metadata, hash_since: Option<SystemTime>) -> Self {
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
        let modified = (kind != Kind::Folder).then(|| metadata.modified().ok());
        let link = (kind == Kind::Link)
            .then(|| fs::read_link(path).ok())
            .flatten();
        let content = if kind == Kind::File
            && hash_since.is_some_and(|since| modified.flatten().is_none_or(|t| t >= since))
        {
            File::open(path)
                .ok()
                .and_then(|file| reader_digest(file).ok())
        } else {
            None
        };
        Self {
            kind,
            permissions: metadata.permissions(),
            file,
            written: modified.map(|modified| (metadata.len(), modified, changed)),
            link,
            content,
        }
    }

    /// Note that nobody can read it, whoever it belongs to.
    fn lock(&mut self) {
        #[cfg(unix)]
        {
            self.permissions = std::os::unix::fs::PermissionsExt::from_mode(0o0);
        }
    }

    /// Its size in bytes; none for a folder.
    pub fn size(&self) -> u64 {
        self.written.map_or(0, |(size, ..)| size)
    }
}

/// Everything in `folder`, except entries for whose full path `leave_out` holds.
pub fn stamps(folder: &Path, leave_out: impl Fn(&Path) -> bool) -> io::Result<Stamps> {
    stamps_with(folder, leave_out, None)
}

/// Like [`stamps`], and hashes regular files modified since `hash_since` so same-length edits
/// within a coarse filesystem clock tick are still detected.
pub fn stamps_since(
    folder: &Path,
    leave_out: impl Fn(&Path) -> bool,
    hash_since: SystemTime,
) -> io::Result<Stamps> {
    stamps_with(folder, leave_out, Some(hash_since))
}

fn stamps_with(
    folder: &Path,
    leave_out: impl Fn(&Path) -> bool,
    hash_since: Option<SystemTime>,
) -> io::Result<Stamps> {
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
            let entry_path = entry.path();
            if leave_out(&entry_path) {
                continue;
            }
            let path = inner.join(entry.file_name());
            let metadata = match entry.metadata() {
                // Its folder can be listed and not entered.
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => continue,
                metadata => metadata.map_err(failed)?,
            };
            let stamp = Stamp::of(&entry_path, &metadata, hash_since);
            if stamp.kind == Kind::Folder {
                folders.push(path.clone());
            }
            stamps.insert(path, stamp);
        }
    }
    Ok(stamps)
}

/// A path, and what was and is there.
pub type Difference = (PathBuf, Option<Stamp>, Option<Stamp>);

/// Where two of them differ, in order of the paths. Goes through both only once: a project can
/// have very many files, and a run changes few of them.
pub fn differing(before: &Stamps, after: &Stamps) -> Vec<Difference> {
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

/// Put copies of the sources, which are in order of their paths, into the empty `folder`. Returns
/// what is in it then.
pub fn fill(folder: &Path, sources: &[Source]) -> io::Result<Stamps> {
    fill_with(folder, sources, None)
}

/// Like [`fill`], and hashes regular files modified since `hash_since`.
pub fn fill_since(folder: &Path, sources: &[Source], hash_since: SystemTime) -> io::Result<Stamps> {
    fill_with(folder, sources, Some(hash_since))
}

fn fill_with(
    folder: &Path,
    sources: &[Source],
    hash_since: Option<SystemTime>,
) -> io::Result<Stamps> {
    for source in sources {
        let to = folder.join(&source.to);
        fs::create_dir_all(to.parent().unwrap_or(&to))?;
        for (path, stamp) in &source.content {
            place(folder, sources, &join(&source.to, path), stamp)?;
        }
    }
    // Last, because nothing can be put into some of them after that.
    for source in sources {
        for (path, stamp) in source.content.iter().rev() {
            if stamp.kind == Kind::Folder {
                let there = folder.join(join(&source.to, path));
                fs::set_permissions(there, stamp.permissions.clone())?;
            }
        }
    }
    stamps_with(folder, |_| false, hash_since)
}

/// Put what belongs at `path` into the copy in `folder`.
fn place(folder: &Path, sources: &[Source], path: &Path, stamp: &Stamp) -> io::Result<()> {
    let to = folder.join(path);
    let Some((source, inner)) = source_of(sources, path) else {
        // Only the folders around a source have none.
        return fs::create_dir(to);
    };
    let from = join(&source.from, inner);
    match stamp.kind {
        Kind::Folder => fs::create_dir(to),
        Kind::File => match copy_file(&from, &to) {
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => locked_file(&to),
            copied => copied,
        },
        Kind::Link => link_target(folder, sources, path).and_then(|target| copy_link(&target, &to)),
        // A socket or a pipe is nothing without the process behind it.
        Kind::Other => Ok(()),
    }
    .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", from.display())))
}

/// The source of what is at `path` in a copy, and the path from there.
fn source_of<'a>(sources: &'a [Source], path: &'a Path) -> Option<(&'a Source, &'a Path)> {
    let mut sources = sources.iter();
    sources.find_map(|source| Some((source, path.strip_prefix(&source.to).ok()?)))
}

/// Like [`Path::join`], but adds no `/` for an empty path: a file cannot be opened with it.
fn join(path: &Path, inner: &Path) -> PathBuf {
    if inner.as_os_str().is_empty() {
        path.to_owned()
    } else {
        path.join(inner)
    }
}

/// Where the link at `path` leads in the copy in `folder`: into the copy when the link of the
/// source leads into a source, and to the same place as that link otherwise.
pub fn link_target(folder: &Path, sources: &[Source], path: &Path) -> io::Result<PathBuf> {
    let (own, inner) = source_of(sources, path).ok_or(io::ErrorKind::NotFound)?;
    let link = join(&own.from, inner);
    let target = match link.canonicalize() {
        Ok(target) => target,
        // It leads nowhere yet, but a program may write there.
        Err(_) => {
            fs::read_link(&link)?;
            crate::folder::place(&link)
        }
    };
    // Its own source first: another one can be made of the same files.
    let mut sources = std::iter::once(own).chain(sources);
    let inside = sources.find_map(|source| {
        let inner = target.strip_prefix(&source.from).ok()?;
        Some(join(&folder.join(&source.to), inner))
    });
    Ok(inside.unwrap_or(target))
}

/// Whether the file or link at `path` of the copy in `folder`, of which only the [`Stamp`]
/// differs, is still what its source has: a file with the same content, or a link that leads to
/// the same place. What no source has never is.
pub fn is_unchanged(folder: &Path, sources: &[Source], path: &Path) -> io::Result<bool> {
    let Some((source, inner)) = source_of(sources, path) else {
        return Ok(false);
    };
    let (there, from) = (folder.join(path), join(&source.from, inner));
    if fs::symlink_metadata(&there)?.is_symlink() {
        let target = fs::read_link(&there)?;
        return Ok(fs::read_link(&from)? == target || link_target(folder, sources, path)? == target);
    }
    // The source is in the project folder, where it may be gone by now.
    let Ok(metadata) = fs::metadata(&from) else {
        return Ok(false);
    };
    Ok(fs::metadata(&there)?.len() == metadata.len()
        && reader_digest(File::open(there)?)? == reader_digest(File::open(from)?)?)
}

/// Make the copy in `folder` what it was `before` a run that left it `differing`. Returns false
/// when only a new copy is.
pub fn put_back(
    folder: &Path,
    sources: &[Source],
    before: &mut Stamps,
    differing: &[Difference],
) -> io::Result<bool> {
    put_back_since(folder, sources, before, differing, None)
}

/// Like [`put_back`], updating restored stamps with `hash_since` for coarse-clock isolation.
pub fn put_back_since(
    folder: &Path,
    sources: &[Source],
    before: &mut Stamps,
    differing: &[Difference],
    hash_since: Option<SystemTime>,
) -> io::Result<bool> {
    let kind = |stamp: &Option<Stamp>| stamp.as_ref().map(|stamp| stamp.kind);
    // The whole copy is gone, or a folder was locked or unlocked.
    if differing.iter().any(|(path, before, after)| {
        before.is_some() && path.components().count() == 1
            || kind(before) == Some(Kind::Folder) && kind(before) == kind(after)
    }) {
        return Ok(false);
    }
    let was_written = |before: &Option<Stamp>, after: &Option<Stamp>| {
        let both = before.as_ref().zip(after.as_ref());
        both.is_some_and(|(before, after)| {
            (before.kind, before.file, &before.permissions)
                == (Kind::File, after.file, &after.permissions)
                && after.kind == Kind::File
                && is_writable(&after.permissions)
        })
    };
    // Remove newly created folders (including locked or non-empty ones) first.
    for (path, _, after) in differing {
        if kind(after) == Some(Kind::Folder) {
            remove_all(&folder.join(path))?;
        }
    }
    // Backwards, so that a folder is empty before it goes.
    for (path, before, after) in differing.iter().rev() {
        let there = folder.join(path);
        match kind(after) {
            None | Some(Kind::Folder) => {}
            Some(_) if was_written(before, after) => {}
            Some(_) => match remove_file(&there) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                removed => removed?,
            },
        }
    }
    let (mut again, mut touched) = (BTreeSet::new(), BTreeSet::new());
    for (path, before, after) in differing {
        let Some(stamp) = before else { continue };
        touched.insert(path.clone());
        let there = folder.join(path);
        if was_written(before, after) {
            if let Some((source, inner)) = source_of(sources, path)
                && has_one_name(&there)?
            {
                copy_file(&join(&source.from, inner), &there)?;
                continue;
            }
            // The other name may be outside the copy, and would be written as well.
            remove_file(&there)?;
        }
        place(folder, sources, path, stamp)?;
        again.insert(path.parent().unwrap_or(path).to_owned());
    }
    for (path, before, _) in differing.iter().rev() {
        if let Some(stamp) = before.as_ref().filter(|stamp| stamp.kind == Kind::Folder) {
            fs::set_permissions(folder.join(path), stamp.permissions.clone())?;
        }
    }
    for inner in &again {
        touched.extend(sort(folder, before, inner)?);
    }
    for path in touched {
        let full = folder.join(&path);
        let stamp = Stamp::of(&full, &fs::symlink_metadata(&full)?, hash_since);
        before.insert(path, stamp);
    }
    Ok(true)
}

fn is_writable(permissions: &Permissions) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        permissions.mode() & 0o200 != 0
    }
    #[cfg(not(unix))]
    {
        !permissions.readonly()
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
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

/// Give what is in `inner` of the copy in `folder` the order it had in a new copy. A file that was
/// made again would otherwise have another place in the list of its folder, and a program can see
/// that. Returns what was moved for it.
fn sort(folder: &Path, before: &Stamps, inner: &Path) -> io::Result<Vec<PathBuf>> {
    let aside = folder.join("ata-aside");
    fs::create_dir(&aside)?;
    let entries = before.range(inner.to_owned()..);
    let entries = entries.take_while(|(path, _)| path.starts_with(inner));
    let paths: Vec<_> = entries
        .filter(|(path, stamp)| path.parent() == Some(inner) && stamp.kind != Kind::Other)
        .map(|(path, _)| path.clone())
        .collect();
    let names: Vec<_> = paths.iter().filter_map(|path| path.file_name()).collect();
    let there = folder.join(inner);
    for name in &names {
        fs::rename(there.join(name), aside.join(name))?;
    }
    for name in &names {
        fs::rename(aside.join(name), there.join(name))?;
    }
    fs::remove_dir(aside)?;
    Ok(paths)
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

/// A file in a folder with copies that stays locked as long as its ATA runs.
const LOCK: &str = "ata-copies.lock";

/// Whether `path` is a folder like `root`, whose name starts with `prefix`, of this ATA or of
/// another one.
pub fn holds_copies(path: &Path, root: &Path, prefix: &str) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with(prefix) && path.parent() == root.parent()
}

/// A temporary folder that holds copies; removed on drop. When its ATA is killed, another one finds
/// it by the start of its name and removes it.
#[derive(Debug)]
pub struct Root {
    /// The folder.
    pub path: PathBuf,
    prefix: &'static str,
    lock: Option<File>,
}

impl Root {
    /// Use the new, empty folder at `path`, whose name starts with `prefix`. Every folder with that
    /// prefix has to be one like this.
    pub fn new(path: PathBuf, prefix: &'static str) -> io::Result<Self> {
        let mut root = Self {
            path,
            prefix,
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
        lock()?;
        Ok(root)
    }

    /// Remove what an ATA that was killed left behind. What cannot be removed is not in the way.
    pub fn remove_abandoned(&self) {
        let around = self.path.parent().unwrap_or(&self.path);
        for entry in fs::read_dir(around).into_iter().flatten().flatten() {
            let path = entry.path();
            if path == self.path {
                continue;
            }
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if !is_folder || !holds_copies(&path, &self.path, self.prefix) {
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
pub fn remove_all(folder: &Path) -> io::Result<()> {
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
    #[cfg(windows)]
    #[allow(clippy::permissions_set_readonly_false)]
    if removed.is_err() {
        let mut folders = vec![folder.to_owned()];
        while let Some(folder) = folders.pop() {
            let meta = fs::symlink_metadata(&folder)?;
            if !meta.is_symlink() {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    fs::set_permissions(&folder, perms)?;
                }
            }
            for entry in fs::read_dir(&folder)? {
                let entry = entry?;
                let path = entry.path();
                let meta = fs::symlink_metadata(&path)?;
                if meta.is_symlink() {
                    continue;
                }
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    fs::set_permissions(&path, perms)?;
                }
                if meta.is_dir() {
                    folders.push(path);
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

/// `bytes` with `new` in place of each of `paths`: which copy a program ran in is not what it did.
/// `goes_on` tells from the bytes after a path whether they make it another, longer one.
pub fn replace_paths(
    bytes: Vec<u8>,
    paths: &[impl AsRef<[u8]>],
    new: &[u8],
    goes_on: impl Fn(&[u8]) -> bool,
) -> Vec<u8> {
    let starts = |byte: &u8| {
        let mut paths = paths.iter();
        paths.any(|path| path.as_ref().first() == Some(byte))
    };
    let mut result = Vec::new();
    // Up to where `bytes` are in the result, and where the next path can start.
    let (mut done, mut at) = (0, 0);
    // Few outputs hold a path, and most bytes do not start one.
    while let Some(next) = bytes[at..].iter().position(starts) {
        at += next;
        let there = paths.iter().map(AsRef::as_ref).filter(|path| {
            let after = bytes[at..].strip_prefix(*path);
            after.is_some_and(|after| !goes_on(after))
        });
        let Some(length) = there.map(<[u8]>::len).max() else {
            at += 1;
            continue;
        };
        result.extend_from_slice(&bytes[done..at]);
        result.extend_from_slice(new);
        at += length;
        done = at;
    }
    if done == 0 {
        return bytes;
    }
    result.extend_from_slice(&bytes[done..]);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy, in `copy/run`, of the folder `data` and the file `one.txt` of a project.
    struct TestCopy {
        _around: tempfile::TempDir,
        project: PathBuf,
        folder: PathBuf,
        sources: Vec<Source>,
        before: Stamps,
    }

    impl TestCopy {
        fn new(prepare: impl FnOnce(&Path)) -> Self {
            let around = tempfile::tempdir().unwrap();
            let root = around.path().canonicalize().unwrap();
            let (project, folder) = (root.join("project"), root.join("copy"));
            fs::create_dir_all(project.join("data/deep")).unwrap();
            for (path, text) in [
                ("data/a.txt", "a"),
                ("data/b", "b"),
                ("data/c", "c"),
                ("data/deep/d.txt", "d"),
                ("one.txt", "one"),
            ] {
                fs::write(project.join(path), text).unwrap();
            }
            prepare(&project);
            let source = |from: &str, to: &str| {
                let leave_out = |path: &Path| path.ends_with("left-out");
                Source::read(project.join(from), to.into(), leave_out).unwrap()
            };
            let sources = vec![
                source("data", "run/inner/files"),
                source("one.txt", "run/other.txt"),
            ];
            let before = fill(&folder, &sources).unwrap();
            Self {
                _around: around,
                project,
                folder,
                sources,
                before,
            }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.folder.join("run").join(path)
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.at(path)).unwrap()
        }

        /// Whether everything could be put back. The copy is then what it was.
        fn put_back(&mut self) -> bool {
            let after = stamps(&self.folder, |_| false).unwrap();
            let differing = differing(&self.before, &after);
            assert!(!differing.is_empty());
            let (folder, sources) = (&self.folder, &self.sources);
            if !put_back(folder, sources, &mut self.before, &differing).unwrap() {
                return false;
            }
            assert_eq!(stamps(&self.folder, |_| false).unwrap(), self.before);
            true
        }
    }

    #[test]
    fn a_copy_is_made_of_several_sources_and_put_back() {
        let mut copy = TestCopy::new(|project| {
            fs::write(project.join("data/left-out"), "x").unwrap();
            fs::create_dir(project.join("data/deep/left-out")).unwrap();
        });
        let paths: Vec<_> = copy.before.keys().map(PathBuf::from).collect();
        let expected = [
            "run",
            "run/inner",
            "run/inner/files",
            "run/inner/files/a.txt",
            "run/inner/files/b",
            "run/inner/files/c",
            "run/inner/files/deep",
            "run/inner/files/deep/d.txt",
            "run/other.txt",
        ];
        assert_eq!(paths, expected.map(PathBuf::from));
        let modified = |path: PathBuf| fs::metadata(path).unwrap().modified().unwrap();
        for _ in 0..2 {
            fs::write(copy.at("other.txt"), "changed").unwrap();
            // Also a folder that no source has.
            fs::remove_dir_all(copy.at("inner")).unwrap();
            fs::create_dir_all(copy.at("new/deep")).unwrap();
            fs::write(copy.at("new/deep/x"), "x").unwrap();
            fs::write(copy.at("../beside"), "x").unwrap();
            assert!(copy.put_back());
            assert_eq!(copy.read("other.txt"), "one");
            assert_eq!(copy.read("inner/files/deep/d.txt"), "d");
            assert_eq!(
                modified(copy.at("other.txt")),
                modified(copy.project.join("one.txt"))
            );
        }
        fs::remove_dir_all(copy.at("")).unwrap();
        assert!(!copy.put_back());
    }

    #[cfg(unix)]
    #[test]
    fn a_written_file_is_put_back_but_not_under_another_name() {
        let mut copy = TestCopy::new(|_| {});
        let (file, second) = (copy.at("inner/files/a.txt"), copy.project.join("second"));
        fs::write(&file, "result").unwrap();
        assert!(copy.put_back());
        assert_eq!(fs::read(&file).unwrap(), b"a");

        fs::write(&file, "result").unwrap();
        fs::hard_link(&file, &second).unwrap();
        assert!(copy.put_back());
        assert_eq!(fs::read(&file).unwrap(), b"a");
        assert_eq!(fs::read(&second).unwrap(), b"result");
    }

    #[test]
    fn what_was_replaced_or_removed_is_put_back_in_its_place() {
        let mut copy = TestCopy::new(|_| {});
        let files = copy.at("inner/files");
        let list = || -> Vec<_> {
            let entries = fs::read_dir(&files).unwrap();
            entries.map(|entry| entry.unwrap().file_name()).collect()
        };
        let before = list();
        for _ in 0..2 {
            fs::write(files.join("new"), "result").unwrap();
            fs::rename(files.join("new"), files.join("b")).unwrap();
            fs::remove_file(files.join("c")).unwrap();
            fs::remove_dir_all(files.join("deep")).unwrap();
            fs::write(files.join("deep"), "a file now").unwrap();
            assert!(copy.put_back());
            assert_eq!(list(), before);
            assert_eq!(copy.read("inner/files/b"), "b");
            assert_eq!(copy.read("inner/files/deep/d.txt"), "d");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_leads_into_the_copy_and_is_never_written_through() {
        use std::os::unix::fs::symlink;
        let mut copy = TestCopy::new(|project| {
            fs::write(project.join("outside.txt"), "outside").unwrap();
            let link = |to: &Path, name: &str| symlink(to, project.join(name)).unwrap();
            link("deep/d.txt".as_ref(), "data/inside");
            link("../outside.txt".as_ref(), "data/outside");
            link(&project.join("one.txt"), "data/one");
            link("later".as_ref(), "data/later");
        });
        let leads = |copy: &TestCopy, name: &str| fs::read_link(copy.at("inner/files").join(name));
        let outside = copy.project.join("outside.txt");
        for _ in 0..2 {
            for (name, target) in [
                ("inside", copy.at("inner/files/deep/d.txt")),
                ("outside", outside.clone()),
                ("one", copy.at("other.txt")),
                ("later", copy.at("inner/files/later")),
            ] {
                assert_eq!(leads(&copy, name).unwrap(), target);
            }
            // A link where a file was, a link that leads elsewhere, and a file where a link was.
            for name in ["a.txt", "inside", "outside"] {
                fs::remove_file(copy.at("inner/files").join(name)).unwrap();
            }
            symlink(&outside, copy.at("inner/files/a.txt")).unwrap();
            symlink(&outside, copy.at("inner/files/inside")).unwrap();
            fs::write(copy.at("inner/files/outside"), "a file now").unwrap();
            assert!(copy.put_back());
            assert_eq!(copy.read("inner/files/a.txt"), "a");
            assert_eq!(fs::read(&outside).unwrap(), b"outside");
        }
    }

    #[cfg(unix)]
    #[test]
    fn permissions_are_copied_and_put_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let set = |path: &Path, mode| {
            fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        };
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let mut copy = TestCopy::new(|project| {
            set(&project.join("one.txt"), 0o755);
            set(&project.join("data/deep"), 0o500);
            set(&project.join("data"), 0o500);
        });
        let (file, folder) = (copy.at("other.txt"), copy.at("inner/files"));
        assert_eq!((mode(&file), mode(&folder)), (0o755, 0o500));
        assert_eq!(mode(&folder.join("deep")), 0o500);
        set(&file, 0o600);
        assert!(copy.put_back());
        assert_eq!(mode(&file), 0o755);
        // What was in an unlocked folder may have changed in ways that cannot be put back.
        set(&folder, 0o700);
        assert!(!copy.put_back());
        remove_all(&copy.folder).unwrap();
        assert!(!copy.folder.exists());
        set(&copy.project.join("data"), 0o700);
    }

    #[test]
    fn only_whole_paths_are_replaced() {
        let shown = |text: &str| {
            let paths = ["/tmp/x/run", "/real/tmp/x/run"];
            let goes_on = |after: &[u8]| after.first() == Some(&b'2');
            String::from_utf8(replace_paths(text.into(), &paths, b"/new", goes_on)).unwrap()
        };
        assert_eq!(shown("/tmp/x/run"), "/new");
        assert_eq!(
            shown("//tmp/x/run/a /tmp/x/run2 /real/tmp/x/run\n"),
            "//new/a /tmp/x/run2 /new\n"
        );
        assert_eq!(shown("/tmp/x/ru"), "/tmp/x/ru");
        assert_eq!(shown(""), "");
    }

    #[test]
    fn only_what_a_killed_ata_left_is_removed() {
        let around = tempfile::tempdir().unwrap();
        let new = |name: &str| {
            let path = around.path().join(name);
            fs::create_dir(&path).unwrap();
            Root::new(path, "ata-test-").unwrap()
        };
        let (running, killed) = (new("ata-test-1"), new("ata-test-2"));
        let mut killed = std::mem::ManuallyDrop::new(killed);
        killed.lock = None;
        // Without a lock it is not known to be abandoned.
        let unknown = around.path().join("ata-test-3");
        fs::create_dir(&unknown).unwrap();
        // Other tests hold its lock for the moment in which they start a process.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while killed.path.exists() && std::time::Instant::now() < deadline {
            running.remove_abandoned();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(running.path.exists() && unknown.exists() && !killed.path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_touched_read_only_file_is_put_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let set = |path: &Path, mode| {
            fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        };
        let mut copy = TestCopy::new(|project| {
            set(&project.join("one.txt"), 0o444);
        });
        let file = copy.at("other.txt");
        // Touch mtime on a read-only file while keeping its 0444 permissions and inode.
        set(&file, 0o644);
        fs::write(&file, "touched").unwrap();
        set(&file, 0o444);
        assert!(copy.put_back());
        assert_eq!(copy.read("other.txt"), "one");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o444
        );
        set(&copy.project.join("one.txt"), 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn a_scenario_created_locked_folder_is_removed_on_put_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let set = |path: &Path, mode| {
            fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        };
        let mut copy = TestCopy::new(|_| {});
        for (name, mode) in [("new_ro", 0o500), ("new_locked", 0o000)] {
            let dir = copy.at(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("x"), "x").unwrap();
            set(&dir, mode);
            assert!(copy.put_back(), "put_back failed for mode {mode:o}");
            assert!(!dir.exists(), "{name} should be removed");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_relative_link_escaping_source_stays_outside_the_copy() {
        use std::os::unix::fs::symlink;
        let copy = TestCopy::new(|project| {
            symlink(
                "../../../missing_dir/file",
                project.join("data/deep/escape"),
            )
            .unwrap();
        });
        let target = fs::read_link(copy.at("inner/files/deep/escape")).unwrap();
        assert_eq!(
            target,
            copy.project.parent().unwrap().join("missing_dir/file")
        );
        assert!(!target.starts_with(&copy.folder));
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_symlink_with_same_target_length_is_detected_and_put_back() {
        use std::os::unix::fs::symlink;
        let mut copy = TestCopy::new(|project| {
            symlink("deep/d.txt", project.join("data/inside")).unwrap();
        });
        let rel = PathBuf::from("run/inner/files/inside");
        let link = copy.at("inner/files/inside");
        let original = fs::read_link(&link).unwrap();
        // Same target byte length as deep/d.txt -> deep/e.txt.
        let other = copy.at("inner/files/deep/e.txt");
        assert_eq!(
            original.as_os_str().len(),
            other.as_os_str().len(),
            "targets must have equal length"
        );
        fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();

        let mut after = stamps(&copy.folder, |_| false).unwrap();
        // Simulate reused inode and coarse clock tick where metadata matches.
        let before_stamp = copy.before.get(&rel).unwrap().clone();
        let after_stamp = after.get_mut(&rel).unwrap();
        after_stamp.file = before_stamp.file;
        after_stamp.written = before_stamp.written;

        let diff = differing(&copy.before, &after);
        assert!(
            diff.iter().any(|(path, _, _)| path == &rel),
            "symlink target change must be detected even with matching inode and times"
        );
        assert!(put_back(&copy.folder, &copy.sources, &mut copy.before, &diff).unwrap());
        assert_eq!(fs::read_link(&link).unwrap(), original);
    }

    #[test]
    fn a_fresh_file_overwritten_with_same_length_is_detected_and_put_back() {
        let copy = TestCopy::new(|_| {});
        let started = SystemTime::now()
            .checked_sub(COARSE_TICK)
            .unwrap_or(std::time::UNIX_EPOCH);
        let fresh_folder = copy.folder.with_file_name("fresh-copy");
        let mut before = fill_since(&fresh_folder, &copy.sources, started).unwrap();
        let rel = PathBuf::from("run/other.txt");
        let file = fresh_folder.join(&rel);
        assert!(before.get(&rel).unwrap().content.is_some());

        // Overwrite with different bytes of the exact same length ("one" -> "two").
        fs::write(&file, "two").unwrap();
        let mut after = stamps_since(&fresh_folder, |_| false, started).unwrap();
        // Simulate a coarse filesystem clock tick where mtime/ctime and length match.
        let before_stamp = before.get(&rel).unwrap().clone();
        after.get_mut(&rel).unwrap().written = before_stamp.written;

        let diff = differing(&before, &after);
        assert!(
            diff.iter().any(|(path, _, _)| path == &rel),
            "fresh file content change must be detected even within one coarse tick"
        );
        assert!(
            put_back_since(
                &fresh_folder,
                &copy.sources,
                &mut before,
                &diff,
                Some(started)
            )
            .unwrap()
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "one");
        assert_eq!(
            stamps_since(&fresh_folder, |_| false, started).unwrap(),
            before
        );
    }
}
