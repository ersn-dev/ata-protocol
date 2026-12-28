//! Folders bound as evidence: what belongs to one, and its digest (tool protocol §2.1, §5.3).

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

use ata_types::json::{
    reader_digest,
    serde_json::{Map, Value as Json, json},
};

use crate::json::json_digest;

/// How many links one path may pass, as on Linux.
const MOST_LINKS: usize = 40;

/// Whether an entry with this name is no part of a bound folder. Whoever copies a bound folder
/// must leave it out too: it is not evidence.
pub fn is_left_out(name: &OsStr, ignored_names: &[String]) -> bool {
    name == ".git" || name == ".ata" || ignored_names.iter().any(|ignored| name == ignored.as_str())
}

/// A file or folder of the project that evidence binds, with every link on the way followed.
pub struct ProjectFile {
    /// The project folder.
    root: PathBuf,
    /// The path from the project folder, for messages.
    name: String,
    /// Where the file or folder is.
    pub path: PathBuf,
    /// Whether it is a folder.
    pub is_folder: bool,
}

/// What a bound folder has at one path.
pub struct Entry {
    /// The path from the folder, with `/` between its segments.
    pub path: String,
    /// What is there.
    pub kind: Kind,
}

/// The kinds of entries that evidence binds. A folder with entries is bound by them.
pub enum Kind {
    /// A regular file.
    File,
    /// A folder that holds no entry.
    EmptyFolder,
    /// A symbolic link.
    Link {
        /// What is written in it.
        text: String,
        /// Where it leads.
        place: PathBuf,
    },
}

impl ProjectFile {
    /// Find `path`, relative to the project folder `root`.
    pub fn find(root: &Path, path: &Path) -> Result<Self, String> {
        let root = crate::manifest::canonicalize(root)?;
        let path = root.join(path);
        let name = slash_path(path.strip_prefix(&root).unwrap_or(&path));
        let failed = |err: io::Error| format!("{name}: {err}");
        let place = path.canonicalize().map_err(failed)?;
        let metadata = place.metadata().map_err(failed)?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(format!("{name} is neither a file nor a folder"));
        }
        Ok(Self {
            root,
            name,
            path: place,
            is_folder: metadata.is_dir(),
        })
    }

    /// Everything that the folder holds, in no particular order; nothing for a file. No link may
    /// lead to one of the `closed` places.
    pub fn entries(
        &self,
        ignored_names: &[String],
        closed: &[PathBuf],
    ) -> Result<Vec<Entry>, String> {
        let mut entries = Vec::new();
        let mut folders = Vec::new();
        if self.is_folder {
            folders.push(String::new());
        }
        while let Some(folder) = folders.pop() {
            let failed = |err: io::Error| format!("{}: {err}", self.name_of(&folder));
            let mut empty = true;
            for entry in fs::read_dir(self.path.join(&folder)).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                let name = entry.file_name();
                if is_left_out(&name, ignored_names) {
                    continue;
                }
                empty = false;
                let Some(name) = name.to_str() else {
                    let shown = self.name_of(&joined(&folder, &name.to_string_lossy()));
                    return Err(format!("the name of {shown} is not UTF-8"));
                };
                let path = joined(&folder, name);
                let kind = entry.file_type().map_err(failed)?;
                if kind.is_dir() {
                    folders.push(path);
                    continue;
                }
                let kind = if kind.is_file() {
                    Kind::File
                } else if kind.is_symlink() {
                    self.link(&folder, &path, closed)?
                } else {
                    let shown = self.name_of(&path);
                    return Err(format!("{shown} is neither a file, a folder nor a link"));
                };
                entries.push(Entry { path, kind });
            }
            if empty && !folder.is_empty() {
                entries.push(Entry {
                    path: folder,
                    kind: Kind::EmptyFolder,
                });
            }
        }
        Ok(entries)
    }

    /// The link at `path`, unless it leads to a place that must not be reached or is not bound.
    fn link(&self, folder: &str, path: &str, closed: &[PathBuf]) -> Result<Kind, String> {
        let shown = self.name_of(path);
        let text = fs::read_link(self.path.join(path)).map_err(|err| format!("{shown}: {err}"))?;
        let unbound =
            |place: &Path| place.starts_with(&self.root) && !place.starts_with(&self.path);
        // A link on the way that is not bound could lead elsewhere tomorrow.
        let mut passed_closed = false;
        let mut passed = None;
        let place = follow(&self.path.join(folder), &text, |link| {
            if closed.iter().any(|closed| overlap(closed, link)) {
                passed_closed = true;
            }
            if passed.is_none() && unbound(link) {
                passed = Some(link.to_owned());
            }
        });
        if passed_closed || closed.iter().any(|closed| overlap(closed, &place)) {
            return Err(format!(
                "the link {shown} leads to original files, which the target must not receive"
            ));
        }
        if let Some(place) = passed.or_else(|| unbound(&place).then(|| place.clone())) {
            return Err(format!(
                "the link {shown} leads to {}, which is in the project but not in {}; name the folder that holds both instead",
                slash_path(place.strip_prefix(&self.root).unwrap_or(&place)),
                self.name,
            ));
        }
        if climbs_out(Path::new(folder), &text) {
            return Err(format!(
                "the link {shown} leaves {} by a relative path, which would lead elsewhere in a copy; use an absolute one",
                self.name,
            ));
        }
        if text.is_absolute() && (place.starts_with(&self.root) || place.starts_with(&self.path)) {
            return Err(format!(
                "the link {shown} leads into the project by an absolute path, which would lead back to the project from a copy; use a relative one"
            ));
        }
        let text = text
            .into_os_string()
            .into_string()
            .map_err(|_| format!("the link {shown} does not hold UTF-8 text"))?;
        Ok(Kind::Link { text, place })
    }

    /// The digest that evidence binds: of the bytes of a file, or of what a folder holds.
    pub fn digest(&self, ignored_names: &[String], closed: &[PathBuf]) -> Result<String, String> {
        let hash = |path: &Path, name: &str| {
            file_digest(path).map_err(|err| format!("{}: {err}", self.name_of(name)))
        };
        if !self.is_folder {
            return hash(&self.path, "");
        }
        let mut entries = Map::new();
        for Entry { path, kind } in self.entries(ignored_names, closed)? {
            let entry = match kind {
                Kind::File => json!({"digest": hash(&self.path.join(&path), &path)?}),
                Kind::EmptyFolder => json!({"folder": true}),
                Kind::Link { text, .. } => json!({"link": text}),
            };
            entries.insert(path, entry);
        }
        json_digest(&json!({"format": "folder/0", "entries": Json::Object(entries)}))
    }

    /// The path from the project folder of the entry at `path`.
    pub(crate) fn name_of(&self, path: &str) -> String {
        joined(&self.name, path)
    }
}

fn joined(folder: &str, name: &str) -> String {
    match (folder, name) {
        ("", path) | (path, "") => path.to_owned(),
        _ => format!("{folder}/{name}"),
    }
}

/// `path` with `/` between its segments on every system.
pub fn slash_path(path: &Path) -> String {
    let segments = path.components().filter_map(|part| match part {
        Component::Normal(part) => Some(part.to_string_lossy()),
        Component::ParentDir => Some("..".into()),
        _ => None,
    });
    segments.collect::<Vec<_>>().join("/")
}

/// Whether a link leaves a folder by the relative path `text`. `at` is the path from that folder
/// to the one that holds the link.
pub fn climbs_out(at: &Path, text: &Path) -> bool {
    let mut depth = at.components().count();
    text.is_relative()
        && text.components().any(|part| match part {
            Component::Normal(_) => {
                depth += 1;
                false
            }
            Component::CurDir => false,
            Component::ParentDir if depth > 0 => {
                depth -= 1;
                false
            }
            _ => true,
        })
}

/// Whether one of two places is the other or lies inside it.
pub fn overlap(one: &Path, other: &Path) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

/// Where the absolute `path` leads once every link is followed, also when nothing is there.
pub fn place(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| follow(Path::new(""), path, |_| {}))
}

/// Where `path` leads from the folder `from`; `passed` gets the place of every link on the way.
fn follow(from: &Path, path: &Path, mut passed: impl FnMut(&Path)) -> PathBuf {
    let parts = |path: &Path| -> Vec<OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let mut at = from.to_owned();
    let mut rest = parts(path);
    let mut links = 0;
    while let Some(part) = rest.pop() {
        match Path::new(&part).components().next() {
            Some(Component::Prefix(_)) => at = PathBuf::from(&part),
            Some(Component::RootDir) => {
                at.push(&part);
                // Windows has two spellings of a drive; use the one of `canonicalize`.
                at = at.canonicalize().unwrap_or(at);
            }
            Some(Component::ParentDir) => {
                at.pop();
            }
            Some(Component::Normal(name)) => {
                let next = at.join(name);
                match fs::read_link(&next) {
                    Ok(text) if links < MOST_LINKS => {
                        links += 1;
                        passed(&next);
                        rest.extend(parts(&text));
                    }
                    _ => at = next,
                }
            }
            _ => {}
        }
    }
    at.canonicalize().unwrap_or(at)
}

#[cfg(not(unix))]
fn file_digest(path: &Path) -> io::Result<String> {
    // Without a change time a file can change and look the same.
    reader_digest(File::open(path)?)
}

#[cfg(unix)]
fn file_digest(path: &Path) -> io::Result<String> {
    if let Some(digest) = known::digest(&path.metadata()?) {
        return Ok(digest);
    }
    let file = File::open(path)?;
    // Taken before the bytes are read: a later change shows as another change time.
    let metadata = file.metadata()?;
    let digest = reader_digest(file)?;
    known::remember(&metadata, &digest);
    Ok(digest)
}

/// Digests that this process has computed. One command needs the same revision several times,
/// and a bound folder can hold tens of thousands of files.
#[cfg(unix)]
mod known {
    use std::{
        collections::BTreeMap,
        fs::Metadata,
        os::unix::fs::MetadataExt as _,
        sync::{Mutex, MutexGuard, PoisonError},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    /// Longer than the coarsest file time in use: two changes within one tick look the same.
    const TICK: Duration = Duration::from_secs(3);
    /// Keeps a long-lived server, whose every gate stages new files, from growing forever.
    const MOST: usize = 1 << 18;

    /// Device and inode.
    type File = (u64, u64);
    /// Size, modification time and change time. No program can set the change time.
    type Stamp = (u64, i64, i64, i64, i64);

    static DIGESTS: Mutex<BTreeMap<File, (Stamp, String)>> = Mutex::new(BTreeMap::new());

    fn digests() -> MutexGuard<'static, BTreeMap<File, (Stamp, String)>> {
        DIGESTS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(metadata: &Metadata) -> File {
        (metadata.dev(), metadata.ino())
    }

    fn stamp(metadata: &Metadata) -> Stamp {
        (
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
    }

    pub(super) fn digest(metadata: &Metadata) -> Option<String> {
        let digests = digests();
        let (known, digest) = digests.get(&file(metadata))?;
        (*known == stamp(metadata)).then(|| digest.clone())
    }

    pub(super) fn remember(metadata: &Metadata, digest: &str) {
        let changed = u64::try_from(metadata.ctime()).unwrap_or(0);
        let settled = UNIX_EPOCH + Duration::from_secs(changed) + TICK;
        if SystemTime::now() <= settled {
            return;
        }
        let mut digests = digests();
        if digests.len() >= MOST {
            digests.clear();
        }
        digests.insert(file(metadata), (stamp(metadata), digest.to_owned()));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_digest_of_a_file_that_changed_just_now_is_not_kept() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        fs::write(&file, "one").unwrap();
        let first = file_digest(&file).unwrap();
        assert!(known::digest(&file.metadata().unwrap()).is_none());
        // Same size, and on a coarse clock the same times.
        fs::write(&file, "two").unwrap();
        assert_ne!(file_digest(&file).unwrap(), first);
    }

    #[test]
    fn a_kept_digest_serves_only_the_file_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        // Written long ago, unlike anything a test can make.
        let old = std::env::current_exe().unwrap();
        let digest = file_digest(&old).unwrap();
        if let Some(kept) = known::digest(&old.metadata().unwrap()) {
            assert_eq!(kept, digest);
        }
        let copy = temp.path().join("copy");
        crate::copy_file(&old, &copy).unwrap();
        assert!(known::digest(&copy.metadata().unwrap()).is_none());
        assert_eq!(file_digest(&copy).unwrap(), digest);
    }
}
