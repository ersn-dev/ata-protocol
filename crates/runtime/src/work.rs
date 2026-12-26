//! Working files in `.ata/work`: what `ata diff` remembers between runs. They are notes and no
//! evidence; nothing that verifies reads them.

use std::collections::BTreeMap;

use ata_host::store::FsStore;
use ata_types::{
    api::{ApiError, ErrorCode},
    json::{
        canonical_json, parse_strict,
        serde_json::{Map, Value as Json, json},
    },
};

const SAVED: &str = "diff.json";
const LAST: &str = "last-diff.json";

/// What `ata diff` runs when it is given no commands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedDiff {
    /// Command line of the program that defines the behavior.
    pub old: String,
    /// Command line of the program that must behave the same.
    pub new: String,
    /// Command that builds the new program, run in its folder.
    pub build: Option<String>,
    /// Time limit for each run, in seconds.
    pub timeout_seconds: u64,
    /// Files and folders whose changes do not count.
    pub ignore_files: Vec<String>,
    /// `PATTERN=COMMAND`: files of which a command shows the content.
    pub readers: Vec<String>,
    /// Whether a difference in stderr alone counts as the same.
    pub ignore_stderr: bool,
    /// What a recorded input cannot hold, by scenario id.
    pub marks: BTreeMap<String, Marks>,
    /// Commands that print more inputs, by unit.
    pub generators: BTreeMap<String, Vec<String>>,
}

/// What the author of an input said about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    /// Indexes of the arguments that ATA may change.
    pub args: Vec<usize>,
    /// Whether ATA may change stdin.
    pub stdin: bool,
    /// The sample file that stdin was read from.
    pub sample: Option<String>,
}

impl SavedDiff {
    /// Read what was saved; `None` when nothing was.
    pub fn read(store: &FsStore) -> Result<Option<Self>, ApiError> {
        let Some(text) = store.read_work(SAVED)? else {
            return Ok(None);
        };
        let saved = parse_strict(&text).ok();
        let saved = saved.and_then(|json| Self::from_json(&json));
        saved.map(Some).ok_or_else(|| ApiError {
            code: ErrorCode::InvalidStateFile,
            message: format!(
                ".ata/work/{SAVED} cannot be read; it holds only the options of ata diff, so delete it and give the commands again"
            ),
        })
    }

    /// Replace what was saved.
    pub fn write(&self, store: &FsStore) -> Result<(), ApiError> {
        write(store, SAVED, &self.to_json())
    }

    fn to_json(&self) -> Json {
        let marks = self.marks.iter().map(|(id, marks)| {
            let marks = json!({"args": marks.args, "stdin": marks.stdin, "sample": marks.sample});
            (id.clone(), marks)
        });
        json!({
            "old": self.old,
            "new": self.new,
            "build": self.build,
            "timeout_seconds": self.timeout_seconds,
            "ignore_files": self.ignore_files,
            "readers": self.readers,
            "ignore_stderr": self.ignore_stderr,
            "marks": marks.collect::<Map<_, _>>(),
            "generators": self.generators,
        })
    }

    fn from_json(json: &Json) -> Option<Self> {
        let optional = |value: &Json| match value {
            Json::Null => Some(None),
            value => value.as_str().map(|text| Some(text.to_owned())),
        };
        let marks = json["marks"].as_object()?.iter().map(|(id, marks)| {
            let args = marks["args"].as_array()?.iter();
            let args = args.map(|index| usize::try_from(index.as_u64()?).ok());
            let marks = Marks {
                args: args.collect::<Option<_>>()?,
                stdin: marks["stdin"].as_bool()?,
                sample: optional(&marks["sample"])?,
            };
            Some((id.clone(), marks))
        });
        let generators = json["generators"].as_object()?.iter();
        let generators = generators.map(|(unit, list)| Some((unit.clone(), strings(list)?)));
        Some(Self {
            old: json["old"].as_str()?.to_owned(),
            new: json["new"].as_str()?.to_owned(),
            build: optional(&json["build"])?,
            timeout_seconds: json["timeout_seconds"].as_u64()?,
            ignore_files: strings(&json["ignore_files"])?,
            readers: strings(&json["readers"])?,
            ignore_stderr: json["ignore_stderr"].as_bool()?,
            marks: marks.collect::<Option<_>>()?,
            generators: generators.collect::<Option<_>>()?,
        })
    }
}

/// Keep the last answer of `ata diff`, for the commands that show how the work stands.
pub fn write_last(store: &FsStore, answer: &Json) -> Result<(), ApiError> {
    write(store, LAST, answer)
}

fn write(store: &FsStore, name: &str, json: &Json) -> Result<(), ApiError> {
    let mut text = canonical_json(json).map_err(crate::storage_failure)?;
    text.push('\n');
    store.write_work(name, &text)
}

fn strings(list: &Json) -> Option<Vec<String>> {
    let items = list.as_array()?.iter();
    items.map(|item| item.as_str().map(str::to_owned)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_saved_is_read_again() {
        let root = tempfile::tempdir().unwrap();
        let store = FsStore::with_key_dir(root.path().to_owned(), root.path().join("keys"));
        assert_eq!(SavedDiff::read(&store).unwrap(), None);
        let mut saved = SavedDiff {
            old: "python3 old.py".into(),
            new: "node new.js".into(),
            timeout_seconds: 10,
            ..SavedDiff::default()
        };
        for _ in 0..2 {
            saved.write(&store).unwrap();
            assert_eq!(SavedDiff::read(&store).unwrap().as_ref(), Some(&saved));
            saved.build = Some("npm run build".into());
            saved.ignore_files = vec!["log".into()];
            saved.readers = vec!["a.db=sqlite3 {} .dump".into()];
            saved.ignore_stderr = true;
            let marks = Marks {
                args: vec![0, 2],
                stdin: true,
                sample: Some("a.txt".into()),
            };
            saved.marks.insert("sha256:1".into(), marks);
            saved.generators.insert("main".into(), vec!["gen".into()]);
        }
        store.write_work(SAVED, r#"{"old":1}"#).unwrap();
        let message = SavedDiff::read(&store).unwrap_err().message;
        assert!(message.contains("delete it"), "{message}");
    }
}
