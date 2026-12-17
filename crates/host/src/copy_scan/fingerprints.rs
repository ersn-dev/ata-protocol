//! Fingerprint index: whitespace-normalized windows of original sources and their canonical JSON form.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
};

use ata_types::{
    json::{
        canonical_json, digest, parse_strict,
        serde_json::{Value as Json, json},
    },
    state::StagedObject,
};

use super::{walk::to_portable_path, *};

/// Maximum normalized file length that uses stride 1; longer files use stride 8.
const DENSE_STRIDE_LIMIT: usize = 512;

/// Stride used for normalized files longer than [`DENSE_STRIDE_LIMIT`].
const SPARSE_STRIDE: usize = 8;

/// Truncated SHA-256 hex length per window hash.
pub(super) const WINDOW_HASH_HEX_LEN: usize = 16;

/// Precomputed whitespace-normalized chunk fingerprint index for original source files.
///
/// Stores only truncated SHA-256 hashes of normalized windows and never retains raw original
/// source text.
#[derive(Debug, Clone)]
pub struct FingerprintIndex {
    digest: String,
    pub(super) files: Vec<FileFingerprints>,
    pub(super) lookup: HashMap<String, Vec<(usize, usize)>>,
}

#[derive(Debug, Clone)]
pub(super) struct FileFingerprints {
    pub(super) path: String,
    pub(super) too_small: bool,
    windows: Vec<(usize, String)>,
}

impl FingerprintIndex {
    /// Parse a canonical JSON fingerprint index document.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value =
            parse_strict(text).map_err(|err| format!("invalid fingerprints JSON: {err}"))?;
        let obj = crate::json::fields(&value, &["schema", "window_size", "files"], &[], false)?;
        let schema = crate::json::text(&obj["schema"], "schema")?;
        if schema != FINGERPRINTS_SCHEMA {
            return Err(format!(
                "unsupported fingerprints schema {schema:?}; expected {FINGERPRINTS_SCHEMA:?}"
            ));
        }
        let window_size = obj["window_size"]
            .as_u64()
            .ok_or("window_size must be a nonnegative integer")?;
        if window_size != WINDOW_SIZE as u64 {
            return Err(format!(
                "unsupported fingerprints window_size {window_size}; expected {WINDOW_SIZE}"
            ));
        }
        let raw_files = crate::json::list(&obj["files"], "files")?;
        let mut files = Vec::with_capacity(raw_files.len());
        for entry in raw_files {
            let entry_obj =
                crate::json::fields(entry, &["path", "too_small", "windows"], &[], false)?;
            let path = crate::json::text(&entry_obj["path"], "file path")?.to_owned();
            let too_small = entry_obj["too_small"]
                .as_bool()
                .ok_or("too_small must be a boolean")?;
            let raw_windows = crate::json::list(&entry_obj["windows"], "windows")?;
            if too_small && !raw_windows.is_empty() {
                return Err(format!(
                    "fingerprint entry {path:?} is marked too_small but has windows"
                ));
            }
            let mut windows = Vec::with_capacity(raw_windows.len());
            for item in raw_windows {
                let pair = crate::json::list(item, "window entry")?;
                if pair.len() != 2 {
                    return Err("window entry must be a [offset, hash] pair".into());
                }
                let offset = pair[0]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("window offset must be a nonnegative integer")?;
                let hash = crate::json::text(&pair[1], "window hash")?;
                if !is_window_hash(hash) {
                    return Err(format!("invalid window hash {hash:?}"));
                }
                windows.push((offset, hash.to_owned()));
            }
            files.push(FileFingerprints {
                path,
                too_small,
                windows,
            });
        }
        let canonical = canonical_json(&value)?;
        let digest = digest(&canonical);
        Ok(Self::from_files(digest, files))
    }

    /// The `sha256:` content digest of this canonical fingerprint index document.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    fn from_files(digest: String, files: Vec<FileFingerprints>) -> Self {
        let mut lookup: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for (file_idx, file) in files.iter().enumerate() {
            if file.too_small {
                continue;
            }
            for (offset, hash) in &file.windows {
                lookup
                    .entry(hash.clone())
                    .or_default()
                    .push((file_idx, *offset));
            }
        }
        Self {
            digest,
            files,
            lookup,
        }
    }
}

/// Build a precomputed [`FingerprintIndex`] and its staged canonical JSON object from the
/// original files declared by a tool manifest.
///
/// Returns `Ok(None)` when `original_files` is empty.
pub fn build_fingerprints(
    root: &Path,
    original_files: &[(String, PathBuf)],
) -> Result<Option<(FingerprintIndex, StagedObject)>, String> {
    if original_files.is_empty() {
        return Ok(None);
    }

    let mut by_path: BTreeMap<String, FileFingerprints> = BTreeMap::new();
    let mut window_buf = String::with_capacity(WINDOW_SIZE * 4);

    for (_key, rel_path) in original_files {
        let full_path = root.join(rel_path);
        let bytes =
            fs::read(&full_path).map_err(|err| format!("{}: {err}", full_path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let norm = normalize_whitespace(&text);
        let orig_path = to_portable_path(rel_path);

        let entry = if norm.len() < WINDOW_SIZE {
            FileFingerprints {
                path: orig_path.clone(),
                too_small: true,
                windows: Vec::new(),
            }
        } else {
            let stride = if norm.len() <= DENSE_STRIDE_LIMIT {
                1
            } else {
                SPARSE_STRIDE
            };
            let last_start = norm.len() - WINDOW_SIZE;
            let mut windows = Vec::with_capacity(last_start / stride + 2);
            let mut offset = 0;
            while offset <= last_start {
                let hash = hash_window(&norm[offset..offset + WINDOW_SIZE], &mut window_buf);
                windows.push((offset, hash));
                offset += stride;
            }
            if !last_start.is_multiple_of(stride) {
                let hash =
                    hash_window(&norm[last_start..last_start + WINDOW_SIZE], &mut window_buf);
                windows.push((last_start, hash));
            }
            FileFingerprints {
                path: orig_path.clone(),
                too_small: false,
                windows,
            }
        };
        by_path.insert(orig_path, entry);
    }

    let files: Vec<FileFingerprints> = by_path.into_values().collect();
    let json_files: Vec<Json> = files
        .iter()
        .map(|file| {
            let json_windows: Vec<Json> = file
                .windows
                .iter()
                .map(|(offset, hash)| json!([*offset, hash]))
                .collect();
            json!({
                "path": file.path,
                "too_small": file.too_small,
                "windows": json_windows,
            })
        })
        .collect();
    let doc = json!({
        "schema": FINGERPRINTS_SCHEMA,
        "window_size": WINDOW_SIZE,
        "files": json_files,
    });
    let canonical = canonical_json(&doc)?;
    let doc_digest = digest(&canonical);
    let staged = StagedObject::text(doc_digest.clone(), canonical);
    let index = FingerprintIndex::from_files(doc_digest, files);
    Ok(Some((index, staged)))
}

/// Collapse contiguous Unicode whitespace runs into a single ASCII space and trim ends.
fn normalize_whitespace(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn hash_window(window: &[char], buf: &mut String) -> String {
    buf.clear();
    buf.extend(window.iter().copied());
    let full = digest(buf.as_bytes());
    let hex = full
        .strip_prefix("sha256:")
        .expect("digest is sha256:-prefixed");
    hex[..WINDOW_HASH_HEX_LEN].to_owned()
}

fn is_window_hash(hash: &str) -> bool {
    hash.len() == WINDOW_HASH_HEX_LEN
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn extract_segments(bytes: &[u8]) -> Vec<Vec<char>> {
    if !bytes.contains(&0)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let norm = normalize_whitespace(text);
        return if norm.len() >= WINDOW_SIZE {
            vec![norm]
        } else {
            Vec::new()
        };
    }

    let mut segments = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, &byte) in bytes.iter().enumerate() {
        let printable = matches!(byte, 0x20..=0x7E | b'\t' | b'\n' | b'\r');
        match (start, printable) {
            (None, true) => start = Some(idx),
            (Some(s), false) => {
                if idx - s >= WINDOW_SIZE {
                    let run = std::str::from_utf8(&bytes[s..idx])
                        .expect("printable ASCII bytes are valid UTF-8");
                    let norm = normalize_whitespace(run);
                    if norm.len() >= WINDOW_SIZE {
                        segments.push(norm);
                    }
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start
        && bytes.len() - s >= WINDOW_SIZE
    {
        let run = std::str::from_utf8(&bytes[s..]).expect("printable ASCII bytes are valid UTF-8");
        let norm = normalize_whitespace(run);
        if norm.len() >= WINDOW_SIZE {
            segments.push(norm);
        }
    }
    segments
}
