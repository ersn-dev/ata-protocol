//! Copy-scan fingerprint index building, parsing, canonical serialization, and lookup tables.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    hash::{BuildHasherDefault, Hasher},
    path::{Path, PathBuf},
};

use ata_types::{
    json::{canonical_json, digest, parse_strict, serde_json::Value as Json},
    state::StagedObject,
};

use crate::folder::{Kind, ProjectFile, slash_path};

use super::{
    BYTE_MIX, DENSE_STRIDE_LIMIT, FINGERPRINTS_SCHEMA, LEGACY_FINGERPRINTS_SCHEMA, ROLL_BASE,
    SPARSE_STRIDE, Segment, WINDOW_HASH_HEX_LEN, WINDOW_SIZE, for_each_utf8_window, normalize_text,
    run_parallel, sha256_prefix_u64, slide_roll_ascii,
};

/// Identity hasher for already-uniform 64-bit hash keys (`u64`).
#[derive(Default)]
pub(super) struct U64IdentityHasher(u64);

impl Hasher for U64IdentityHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_mul(ROLL_BASE).wrapping_add(u64::from(b));
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) type FastU64Map<V> = HashMap<u64, V, BuildHasherDefault<U64IdentityHasher>>;

/// Compact power-of-two two-probe Bloom filter sized to stay cache-resident during scans.
#[derive(Debug, Clone)]
pub(super) struct RollFilter {
    bits: Vec<u64>,
    mask: usize,
}

impl RollFilter {
    fn new(expected_items: usize) -> Self {
        let num_bits = expected_items
            .saturating_mul(32)
            .min(1 << 24)
            .next_power_of_two()
            .max(1 << 14);
        Self {
            bits: vec![0u64; num_bits >> 6],
            mask: num_bits - 1,
        }
    }

    #[inline]
    fn insert(&mut self, hash: u64) {
        let b1 = (hash as usize) & self.mask;
        let b2 = ((hash >> 32) as usize) & self.mask;
        self.bits[b1 >> 6] |= 1u64 << (b1 & 63);
        self.bits[b2 >> 6] |= 1u64 << (b2 & 63);
    }

    #[inline(always)]
    pub(super) fn might_contain(&self, hash: u64) -> bool {
        let b1 = (hash as usize) & self.mask;
        if (self.bits[b1 >> 6] & (1u64 << (b1 & 63))) == 0 {
            return false;
        }
        let b2 = ((hash >> 32) as usize) & self.mask;
        (self.bits[b2 >> 6] & (1u64 << (b2 & 63))) != 0
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WindowRecord {
    pub(super) offset: usize,
    pub(super) roll: Option<u64>,
    pub(super) sha256: u64,
}

#[derive(Debug, Clone)]
pub(super) struct FileFingerprints {
    pub(super) path: String,
    pub(super) too_small: bool,
    pub(super) windows: Vec<WindowRecord>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RollEntry {
    pub(super) file_idx: usize,
    pub(super) orig_offset: usize,
    pub(super) sha256: u64,
}

#[derive(Debug, Clone)]
pub(super) enum LookupTable {
    /// Rolling-hash prefilter (`:1` indexes): O(1) per char with SHA-256 confirmation on hits.
    Rolling {
        filter: RollFilter,
        by_roll: FastU64Map<Vec<RollEntry>>,
    },
    /// Legacy SHA-256-only lookup (`:0` indexes): probes raw 64-bit SHA-256 prefixes directly.
    ShaOnly {
        by_sha: FastU64Map<Vec<(usize, usize)>>,
    },
}

/// Precomputed whitespace-normalized chunk fingerprint index for original source files.
///
/// Stores only rolling-hash prefilters and truncated SHA-256 hashes of normalized windows, and
/// never retains raw original source text.
#[derive(Debug, Clone)]
pub struct FingerprintIndex {
    pub(super) digest: String,
    pub(super) files: Vec<FileFingerprints>,
    pub(super) lookup: LookupTable,
}

impl FingerprintIndex {
    /// Parse a canonical JSON fingerprint index document (`:1` or legacy `:0`).
    pub fn parse(text: &str) -> Result<Self, String> {
        let value =
            parse_strict(text).map_err(|err| format!("invalid fingerprints JSON: {err}"))?;
        let obj = crate::json::fields(&value, &["schema", "window_size", "files"], &[], false)?;
        let schema = crate::json::text(&obj["schema"], "schema")?;
        let has_rolling = match schema {
            FINGERPRINTS_SCHEMA => true,
            LEGACY_FINGERPRINTS_SCHEMA => false,
            _ => {
                return Err(format!(
                    "unsupported fingerprints schema {schema:?}; expected {FINGERPRINTS_SCHEMA:?} or {LEGACY_FINGERPRINTS_SCHEMA:?}"
                ));
            }
        };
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
                let tuple = crate::json::list(item, "window entry")?;
                let record = if has_rolling {
                    if tuple.len() != 3 {
                        return Err(
                            "window entry must be a [offset, roll_hash, sha256_hash] triple".into(),
                        );
                    }
                    let offset = tuple[0]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or("window offset must be a nonnegative integer")?;
                    let roll =
                        parse_window_hash(crate::json::text(&tuple[1], "window roll hash")?)?;
                    let sha256 = parse_window_hash(crate::json::text(&tuple[2], "window hash")?)?;
                    WindowRecord {
                        offset,
                        roll: Some(roll),
                        sha256,
                    }
                } else {
                    if tuple.len() != 2 {
                        return Err("window entry must be a [offset, hash] pair".into());
                    }
                    let offset = tuple[0]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or("window offset must be a nonnegative integer")?;
                    let sha256 = parse_window_hash(crate::json::text(&tuple[1], "window hash")?)?;
                    WindowRecord {
                        offset,
                        roll: None,
                        sha256,
                    }
                };
                windows.push(record);
            }
            files.push(FileFingerprints {
                path,
                too_small,
                windows,
            });
        }
        let canonical = canonical_json(&value)?;
        let doc_digest = digest(&canonical);
        Ok(Self::from_files(doc_digest, files, has_rolling))
    }

    /// The `sha256:` content digest of this canonical fingerprint index document, or `""` for
    /// an in-memory index constructed via [`build_index`].
    pub fn digest(&self) -> &str {
        &self.digest
    }

    #[cfg(test)]
    pub(super) fn file_paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|file| file.path.as_str())
    }

    fn from_files(digest: String, files: Vec<FileFingerprints>, has_rolling: bool) -> Self {
        let total_windows: usize = files
            .iter()
            .filter(|f| !f.too_small)
            .map(|f| f.windows.len())
            .sum();
        let lookup = if has_rolling {
            let mut filter = RollFilter::new(total_windows);
            let mut by_roll: FastU64Map<Vec<RollEntry>> =
                FastU64Map::with_capacity_and_hasher(total_windows, Default::default());
            for (file_idx, file) in files.iter().enumerate() {
                if file.too_small {
                    continue;
                }
                for win in &file.windows {
                    let roll = win.roll.expect("rolling index window carries rolling hash");
                    filter.insert(roll);
                    by_roll.entry(roll).or_default().push(RollEntry {
                        file_idx,
                        orig_offset: win.offset,
                        sha256: win.sha256,
                    });
                }
            }
            LookupTable::Rolling { filter, by_roll }
        } else {
            let mut by_sha: FastU64Map<Vec<(usize, usize)>> =
                FastU64Map::with_capacity_and_hasher(total_windows, Default::default());
            for (file_idx, file) in files.iter().enumerate() {
                if file.too_small {
                    continue;
                }
                for win in &file.windows {
                    by_sha
                        .entry(win.sha256)
                        .or_default()
                        .push((file_idx, win.offset));
                }
            }
            LookupTable::ShaOnly { by_sha }
        };
        Self {
            digest,
            files,
            lookup,
        }
    }
}

/// Build a precomputed [`FingerprintIndex`] and its staged canonical JSON object from the
/// original files declared by a tool manifest. A folder counts as the files that it holds, each
/// under its own path from the project folder.
///
/// Returns `Ok(None)` when `original_files` is empty.
pub fn build_fingerprints(
    root: &Path,
    original_files: &[(String, PathBuf)],
    ignored_names: &[String],
) -> Result<Option<(FingerprintIndex, StagedObject)>, String> {
    let Some(files) = collect_and_fingerprint_originals(root, original_files, ignored_names)?
    else {
        return Ok(None);
    };
    let canonical = format_canonical_fingerprints(&files)?;
    let doc_digest = digest(&canonical);
    let staged = StagedObject::text(doc_digest.clone(), canonical);
    let index = FingerprintIndex::from_files(doc_digest, files, true);
    Ok(Some((index, staged)))
}

/// Build an in-memory [`FingerprintIndex`] from `original_files` without serializing or digesting
/// a canonical JSON object. Used by `--env local` when no stored `reproduce` fingerprint digest
/// needs to be matched.
///
/// Returns `Ok(None)` when `original_files` is empty.
pub fn build_index(
    root: &Path,
    original_files: &[(String, PathBuf)],
    ignored_names: &[String],
) -> Result<Option<FingerprintIndex>, String> {
    let Some(files) = collect_and_fingerprint_originals(root, original_files, ignored_names)?
    else {
        return Ok(None);
    };
    Ok(Some(FingerprintIndex::from_files(
        String::new(),
        files,
        true,
    )))
}

fn collect_and_fingerprint_originals(
    root: &Path,
    original_files: &[(String, PathBuf)],
    ignored_names: &[String],
) -> Result<Option<Vec<FileFingerprints>>, String> {
    if original_files.is_empty() {
        return Ok(None);
    }

    let mut paths = BTreeMap::new();
    for (_key, rel_path) in original_files {
        let bound = ProjectFile::find(root, rel_path)?;
        if !bound.is_folder {
            paths.insert(slash_path(rel_path), bound.path);
            continue;
        }
        // A link has no content of its own: what it leads to is another entry, or not bound.
        for entry in bound.entries(ignored_names, &[])? {
            if matches!(entry.kind, Kind::File) {
                paths.insert(bound.name_of(&entry.path), bound.path.join(entry.path));
            }
        }
    }

    let entries: Vec<(String, PathBuf)> = paths.into_iter().collect();
    run_parallel(&entries, |(orig_path, full_path)| {
        fingerprint_original_file(orig_path.clone(), full_path)
    })
    .map(Some)
}

fn fingerprint_original_file(
    orig_path: String,
    full_path: &Path,
) -> Result<FileFingerprints, String> {
    let bytes = fs::read(full_path).map_err(|err| format!("{orig_path}: {err}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let norm = normalize_text(&text);
    let char_len = norm.char_len();

    if char_len < WINDOW_SIZE {
        return Ok(FileFingerprints {
            path: orig_path,
            too_small: true,
            windows: Vec::new(),
        });
    }

    let stride = if char_len <= DENSE_STRIDE_LIMIT {
        1
    } else {
        SPARSE_STRIDE
    };
    let last_start = char_len - WINDOW_SIZE;
    let mut windows = Vec::with_capacity(last_start / stride + 2);

    match &norm {
        Segment::Ascii(seg) => {
            let mut roll = 0u64;
            for &b in &seg[..WINDOW_SIZE] {
                roll = roll
                    .wrapping_mul(ROLL_BASE)
                    .wrapping_add(BYTE_MIX[b as usize]);
            }
            let mut offset = 0usize;
            loop {
                if offset.is_multiple_of(stride) || offset == last_start {
                    let sha256 = sha256_prefix_u64(&seg[offset..offset + WINDOW_SIZE]);
                    windows.push(WindowRecord {
                        offset,
                        roll: Some(roll),
                        sha256,
                    });
                }
                if offset == last_start {
                    break;
                }
                roll = slide_roll_ascii(roll, seg[offset], seg[offset + WINDOW_SIZE]);
                offset += 1;
            }
        }
        Segment::Utf8 { text, .. } => {
            for_each_utf8_window(text, |offset, roll, slice| {
                if offset.is_multiple_of(stride) || offset == last_start {
                    let sha256 = sha256_prefix_u64(slice);
                    windows.push(WindowRecord {
                        offset,
                        roll: Some(roll),
                        sha256,
                    });
                }
            });
        }
    }

    Ok(FileFingerprints {
        path: orig_path,
        too_small: false,
        windows,
    })
}

/// Write RFC 8785 canonical JSON directly without building an intermediate `Value` tree.
/// Keys are emitted in UTF-16 order (`files` < `schema` < `window_size`; `path` < `too_small`
/// < `windows`), and all in-memory offsets stay well within IEEE-754 `MAX_SAFE_INT` (`2^53 - 1`).
pub(super) fn format_canonical_fingerprints(files: &[FileFingerprints]) -> Result<String, String> {
    let total_windows: usize = files.iter().map(|f| f.windows.len()).sum();
    let mut out = String::with_capacity(128 + files.len() * 64 + total_windows * 46);
    out.push_str(r#"{"files":["#);
    for (file_idx, file) in files.iter().enumerate() {
        if file_idx > 0 {
            out.push(',');
        }
        out.push_str(r#"{"path":"#);
        out.push_str(&canonical_json(&Json::String(file.path.clone()))?);
        out.push_str(r#","too_small":"#);
        out.push_str(if file.too_small { "true" } else { "false" });
        out.push_str(r#","windows":["#);
        for (win_idx, win) in file.windows.iter().enumerate() {
            if win_idx > 0 {
                out.push(',');
            }
            let roll = win.roll.expect("freshly built window carries rolling hash");
            out.push('[');
            push_usize(&mut out, win.offset);
            out.push_str(r#",""#);
            push_hex_u64(&mut out, roll);
            out.push_str(r#"",""#);
            push_hex_u64(&mut out, win.sha256);
            out.push_str(r#""]"#);
        }
        out.push_str("]}");
    }
    out.push_str(r#"],"schema":""#);
    out.push_str(FINGERPRINTS_SCHEMA);
    out.push_str(r#"","window_size":"#);
    push_usize(&mut out, WINDOW_SIZE);
    out.push('}');
    Ok(out)
}

fn push_usize(out: &mut String, mut val: usize) {
    if val == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    while val > 0 {
        idx -= 1;
        buf[idx] = b'0' + (val % 10) as u8;
        val /= 10;
    }
    out.push_str(std::str::from_utf8(&buf[idx..]).expect("decimal digits are ASCII"));
}

fn push_hex_u64(out: &mut String, val: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 16];
    for (i, slot) in buf.iter_mut().enumerate() {
        let shift = 60 - i * 4;
        *slot = HEX[((val >> shift) & 0xf) as usize];
    }
    out.push_str(std::str::from_utf8(&buf).expect("hex digits are ASCII"));
}

fn parse_window_hash(hash: &str) -> Result<u64, String> {
    if hash.len() != WINDOW_HASH_HEX_LEN
        || !hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!("invalid window hash {hash:?}"));
    }
    u64::from_str_radix(hash, 16).map_err(|_| format!("invalid window hash {hash:?}"))
}
