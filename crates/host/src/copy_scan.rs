//! Precomputed whitespace-normalized chunk fingerprint copy scan.
//!
//! During baseline reproduction (`original` side), [`build_fingerprints`] hashes 64-char
//! whitespace-normalized windows of each declared original source file into a canonical JSON
//! [`FingerprintIndex`] without storing any raw original source text. During gate verification
//! (`target` side), [`scan_target`] scans the target workspace and any prepared artifacts against
//! that precomputed index.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

use ata_types::{
    api::{CopyScanMatch, CopyScanMatchKind, CopyScanReport, CopyScanStatus},
    json::{
        canonical_json, digest, parse_strict,
        serde_json::{Value as Json, json},
    },
    state::StagedObject,
};

use crate::folder::{Kind, ProjectFile, slash_path};

/// Canonical JSON schema identifier for precomputed copy-scan fingerprint indexes.
pub const FINGERPRINTS_SCHEMA: &str = "urn:ata-protocol:schema:copy-scan-fingerprints:0";

/// Minimum contiguous whitespace-normalized character match length that triggers a failure.
pub const CONTIGUOUS_THRESHOLD: usize = 200;

/// Window size in whitespace-normalized characters.
pub const WINDOW_SIZE: usize = 64;

/// Minimum number of non-overlapping 64-character windows from the same original file that
/// triggers a failure.
pub const WINDOWS_THRESHOLD: usize = 3;

/// Maximum normalized file length that uses stride 1; longer files use stride 8.
const DENSE_STRIDE_LIMIT: usize = 512;

/// Stride used for normalized files longer than [`DENSE_STRIDE_LIMIT`].
const SPARSE_STRIDE: usize = 8;

/// Truncated SHA-256 hex length per window hash.
const WINDOW_HASH_HEX_LEN: usize = 16;

/// Maximum snippet length recorded in a [`CopyScanMatch`].
const MAX_SNIPPET_CHARS: usize = 160;

/// Directory names skipped while walking a target workspace.
const SKIPPED_DIRS: &[&str] = &[".git", ".ata", "__pycache__", "node_modules"];

/// Precomputed whitespace-normalized chunk fingerprint index for original source files.
///
/// Stores only truncated SHA-256 hashes of normalized windows and never retains raw original
/// source text.
#[derive(Debug, Clone)]
pub struct FingerprintIndex {
    digest: String,
    files: Vec<FileFingerprints>,
    lookup: HashMap<String, Vec<(usize, usize)>>,
}

#[derive(Debug, Clone)]
struct FileFingerprints {
    path: String,
    too_small: bool,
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
/// original files declared by a tool manifest. A folder counts as the files that it holds, each
/// under its own path from the project folder.
///
/// Returns `Ok(None)` when `original_files` is empty.
pub fn build_fingerprints(
    root: &Path,
    original_files: &[(String, PathBuf)],
    ignored_names: &[String],
) -> Result<Option<(FingerprintIndex, StagedObject)>, String> {
    if original_files.is_empty() {
        return Ok(None);
    }

    let mut by_path: BTreeMap<String, FileFingerprints> = BTreeMap::new();
    let mut window_buf = String::with_capacity(WINDOW_SIZE * 4);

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
    for (orig_path, full_path) in paths {
        let bytes = fs::read(&full_path).map_err(|err| format!("{orig_path}: {err}"))?;
        let text = String::from_utf8_lossy(&bytes);
        let norm = normalize_whitespace(&text);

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

/// Scan `workspace` and any additional `extra_artifacts` against a precomputed
/// [`FingerprintIndex`], skipping any paths matched by `ignore_paths`.
pub fn scan_target(
    workspace: &Path,
    extra_artifacts: &[PathBuf],
    index: &FingerprintIndex,
    ignore_paths: &[String],
) -> Result<CopyScanReport, String> {
    let mut too_small_files: Vec<String> = index
        .files
        .iter()
        .filter(|file| file.too_small)
        .map(|file| file.path.clone())
        .collect();
    too_small_files.sort();

    if !index.files.iter().any(|file| !file.too_small) {
        return Ok(CopyScanReport {
            status: CopyScanStatus::NotApplicable,
            fingerprints_digest: Some(index.digest().to_owned()),
            reason: Some("no scannable original files (all too small)".into()),
            matches: Vec::new(),
            too_small_files,
        });
    }

    if !index
        .files
        .iter()
        .any(|file| !file.too_small && !is_ignored(&file.path, ignore_paths))
    {
        return Ok(CopyScanReport {
            status: CopyScanStatus::NotApplicable,
            fingerprints_digest: Some(index.digest().to_owned()),
            reason: Some("all scannable original files are ignored by copy_scan.ignore".into()),
            matches: Vec::new(),
            too_small_files,
        });
    }

    let candidates = collect_candidates(workspace, extra_artifacts)?;
    let total_candidates = candidates.len();
    let mut scanned_candidates = 0usize;
    let mut matches = Vec::new();
    let mut window_buf = String::with_capacity(WINDOW_SIZE * 4);

    for (rel_path, full_path) in candidates {
        if is_ignored(&rel_path, ignore_paths) {
            continue;
        }
        scanned_candidates += 1;
        let bytes =
            fs::read(&full_path).map_err(|err| format!("{}: {err}", full_path.display()))?;
        let segments = extract_segments(&bytes);
        if segments.is_empty() {
            continue;
        }
        scan_segments(
            &rel_path,
            &segments,
            index,
            ignore_paths,
            &mut window_buf,
            &mut matches,
        );
    }

    if total_candidates > 0 && scanned_candidates == 0 {
        return Ok(CopyScanReport {
            status: CopyScanStatus::NotApplicable,
            fingerprints_digest: Some(index.digest().to_owned()),
            reason: Some("all target files are ignored by copy_scan.ignore".into()),
            matches: Vec::new(),
            too_small_files,
        });
    }

    if matches.is_empty() {
        Ok(CopyScanReport {
            status: CopyScanStatus::Pass,
            fingerprints_digest: Some(index.digest().to_owned()),
            reason: None,
            matches,
            too_small_files,
        })
    } else {
        let count = matches.len();
        let reason = format!(
            "detected {count} copy-scan match{}",
            if count == 1 { "" } else { "es" }
        );
        Ok(CopyScanReport {
            status: CopyScanStatus::Fail,
            fingerprints_digest: Some(index.digest().to_owned()),
            reason: Some(reason),
            matches,
            too_small_files,
        })
    }
}

/// Report returned when a tool manifest declares no `original_files` to fingerprint.
pub fn not_applicable_no_originals() -> CopyScanReport {
    CopyScanReport {
        status: CopyScanStatus::NotApplicable,
        fingerprints_digest: None,
        reason: Some("no original_files declared in manifest".into()),
        matches: Vec::new(),
        too_small_files: Vec::new(),
    }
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

fn is_ignored(rel_path: &str, ignore_paths: &[String]) -> bool {
    ignore_paths.iter().any(|raw| {
        let ign = raw.trim_end_matches('/');
        if ign.is_empty() {
            return false;
        }
        rel_path == ign
            || rel_path
                .strip_prefix(ign)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn collect_candidates(
    workspace: &Path,
    extra_artifacts: &[PathBuf],
) -> Result<Vec<(String, PathBuf)>, String> {
    let abs_workspace =
        std::path::absolute(workspace).map_err(|err| format!("{}: {err}", workspace.display()))?;
    let mut seen_paths = BTreeSet::new();
    let mut candidates = Vec::new();

    walk_workspace(
        &abs_workspace,
        &abs_workspace,
        &mut seen_paths,
        &mut candidates,
    )?;

    for artifact in extra_artifacts {
        if !artifact.is_file() {
            continue;
        }
        let abs_artifact = std::path::absolute(artifact)
            .map_err(|err| format!("{}: {err}", artifact.display()))?;
        if !seen_paths.insert(abs_artifact.clone()) {
            continue;
        }
        let label = match abs_artifact.strip_prefix(&abs_workspace) {
            Ok(rel) => slash_path(rel),
            Err(_) => abs_artifact
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| slash_path(&abs_artifact)),
        };
        candidates.push((label, abs_artifact));
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(candidates)
}

fn walk_workspace(
    root: &Path,
    dir: &Path,
    seen_paths: &mut BTreeSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))? {
        let entry = entry.map_err(|err| format!("{}: {err}", dir.display()))?;
        entries.push(entry);
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let name = entry.file_name();
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|err| format!("{}: {err}", path.display()))?;
        if file_type.is_dir() {
            if name
                .to_str()
                .is_some_and(|dir_name| SKIPPED_DIRS.contains(&dir_name))
            {
                continue;
            }
            walk_workspace(root, &path, seen_paths, out)?;
        } else if file_type.is_file() || (file_type.is_symlink() && path.is_file()) {
            let abs =
                std::path::absolute(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            if !seen_paths.insert(abs.clone()) {
                continue;
            }
            let rel = abs
                .strip_prefix(root)
                .map(slash_path)
                .unwrap_or_else(|_| slash_path(&abs));
            out.push((rel, abs));
        }
    }
    Ok(())
}

fn extract_segments(bytes: &[u8]) -> Vec<Vec<char>> {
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

#[derive(Debug, Clone, Copy)]
struct WindowHit {
    seg_idx: usize,
    target_pos: usize,
    orig_offset: usize,
}

fn scan_segments(
    target_path: &str,
    segments: &[Vec<char>],
    index: &FingerprintIndex,
    ignore_paths: &[String],
    window_buf: &mut String,
    matches: &mut Vec<CopyScanMatch>,
) {
    let mut hits_by_file: BTreeMap<usize, Vec<WindowHit>> = BTreeMap::new();

    for (seg_idx, seg) in segments.iter().enumerate() {
        if seg.len() < WINDOW_SIZE {
            continue;
        }
        let last_start = seg.len() - WINDOW_SIZE;
        for target_pos in 0..=last_start {
            window_buf.clear();
            window_buf.extend(seg[target_pos..target_pos + WINDOW_SIZE].iter().copied());
            let full = digest(window_buf.as_bytes());
            let hex = &full["sha256:".len().."sha256:".len() + WINDOW_HASH_HEX_LEN];
            if let Some(entries) = index.lookup.get(hex) {
                for &(file_idx, orig_offset) in entries {
                    if is_ignored(&index.files[file_idx].path, ignore_paths) {
                        continue;
                    }
                    hits_by_file.entry(file_idx).or_default().push(WindowHit {
                        seg_idx,
                        target_pos,
                        orig_offset,
                    });
                }
            }
        }
    }

    for (file_idx, mut hits) in hits_by_file {
        let original_path = &index.files[file_idx].path;

        if let Some((seg_idx, start_pos, end_pos)) = find_contiguous_match(&hits) {
            let snippet = make_snippet(&segments[seg_idx][start_pos..end_pos + WINDOW_SIZE]);
            matches.push(CopyScanMatch {
                target_path: target_path.to_owned(),
                original_path: original_path.clone(),
                snippet,
                kind: CopyScanMatchKind::Contiguous,
            });
            continue;
        }

        if let Some((seg_idx, first_pos)) = find_windows_match(&mut hits) {
            let snippet = make_snippet(&segments[seg_idx][first_pos..first_pos + WINDOW_SIZE]);
            matches.push(CopyScanMatch {
                target_path: target_path.to_owned(),
                original_path: original_path.clone(),
                snippet,
                kind: CopyScanMatchKind::Windows,
            });
        }
    }
}

/// Find the longest contiguous diagonal match of at least [`CONTIGUOUS_THRESHOLD`] chars.
/// Returns `(seg_idx, start_pos, last_window_start_pos)`.
fn find_contiguous_match(hits: &[WindowHit]) -> Option<(usize, usize, usize)> {
    let mut by_diag: BTreeMap<(usize, isize), Vec<usize>> = BTreeMap::new();
    for hit in hits {
        let diag = hit.target_pos as isize - hit.orig_offset as isize;
        by_diag
            .entry((hit.seg_idx, diag))
            .or_default()
            .push(hit.target_pos);
    }

    let mut best: Option<(usize, usize, usize, usize)> = None; // (len, seg_idx, start, end)
    for ((seg_idx, _diag), mut positions) in by_diag {
        positions.sort_unstable();
        positions.dedup();
        let mut span_start = positions[0];
        let mut span_end = positions[0];
        for &pos in &positions[1..] {
            if pos - span_end <= WINDOW_SIZE {
                span_end = pos;
            } else {
                consider_span(&mut best, seg_idx, span_start, span_end);
                span_start = pos;
                span_end = pos;
            }
        }
        consider_span(&mut best, seg_idx, span_start, span_end);
    }

    best.map(|(_, seg_idx, start, end)| (seg_idx, start, end))
}

fn consider_span(
    best: &mut Option<(usize, usize, usize, usize)>,
    seg_idx: usize,
    start: usize,
    end: usize,
) {
    let span_len = end + WINDOW_SIZE - start;
    if span_len >= CONTIGUOUS_THRESHOLD
        && best.is_none_or(|(best_len, _, _, _)| span_len > best_len)
    {
        *best = Some((span_len, seg_idx, start, end));
    }
}

/// Greedily count non-overlapping matched 64-char windows; returns the first matched window
/// `(seg_idx, target_pos)` if at least [`WINDOWS_THRESHOLD`] non-overlapping windows match.
fn find_windows_match(hits: &mut [WindowHit]) -> Option<(usize, usize)> {
    hits.sort_unstable_by_key(|hit| (hit.seg_idx, hit.target_pos));
    let mut count = 0usize;
    let mut first: Option<(usize, usize)> = None;
    let mut prev: Option<(usize, usize)> = None; // (seg_idx, prev_end)

    for hit in hits.iter() {
        let non_overlapping = match prev {
            None => true,
            Some((prev_seg, prev_end)) => hit.seg_idx != prev_seg || hit.target_pos >= prev_end,
        };
        if non_overlapping {
            if first.is_none() {
                first = Some((hit.seg_idx, hit.target_pos));
            }
            count += 1;
            prev = Some((hit.seg_idx, hit.target_pos + WINDOW_SIZE));
            if count >= WINDOWS_THRESHOLD {
                return first;
            }
        }
    }
    None
}

fn make_snippet(chars: &[char]) -> String {
    if chars.len() <= MAX_SNIPPET_CHARS {
        chars.iter().collect()
    } else {
        let mut snippet: String = chars[..MAX_SNIPPET_CHARS - 3].iter().collect();
        snippet.push_str("...");
        snippet
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    const SAMPLE_ORIGINAL: &str = "\
def compute_invoice_total(line_items, tax_rate, discount_cents):
    subtotal_cents = 0
    for item in line_items:
        unit_price = item['unit_price_cents']
        quantity = item['quantity']
        if quantity < 0 or unit_price < 0:
            raise ValueError('negative quantity or price is not allowed')
        subtotal_cents += unit_price * quantity
    discounted = max(0, subtotal_cents - discount_cents)
    tax_cents = int(round(discounted * tax_rate))
    return {
        'subtotal_cents': subtotal_cents,
        'discounted_cents': discounted,
        'tax_cents': tax_cents,
        'total_cents': discounted + tax_cents,
    }
";

    #[test]
    fn contiguous_copy_with_altered_whitespace_fails() {
        let root = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/invoice.py"), SAMPLE_ORIGINAL).unwrap();

        let (index, staged) = build_fingerprints(
            root.path(),
            &[("invoice".into(), PathBuf::from("src/invoice.py"))],
            &[],
        )
        .unwrap()
        .expect("non-empty original_files produces index");

        let parsed = FingerprintIndex::parse(std::str::from_utf8(&staged.bytes).unwrap()).unwrap();
        assert_eq!(parsed.digest(), index.digest());

        // Reformat indentation and newlines while keeping the same logic/tokens.
        let reformatted = SAMPLE_ORIGINAL
            .lines()
            .map(|line| format!("        {}\t", line.trim()))
            .collect::<Vec<_>>()
            .join("\r\n\r\n");
        fs::write(workspace.path().join("invoice_copy.py"), reformatted).unwrap();

        let report = scan_target(workspace.path(), &[], &parsed, &[]).unwrap();
        assert_eq!(report.status, CopyScanStatus::Fail);
        assert_eq!(report.fingerprints_digest.as_deref(), Some(parsed.digest()));
        assert!(report.reason.is_some());
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.matches[0].kind, CopyScanMatchKind::Contiguous);
        assert_eq!(report.matches[0].target_path, "invoice_copy.py");
        assert_eq!(report.matches[0].original_path, "src/invoice.py");
        assert!(!report.matches[0].snippet.is_empty());
        assert!(report.matches[0].snippet.chars().count() <= MAX_SNIPPET_CHARS);
    }

    #[test]
    fn three_non_overlapping_windows_fail_as_windows_kind() {
        let root = tempdir().unwrap();
        let workspace = tempdir().unwrap();

        let chunk_a = "alpha_segment_unique_payload_0123456789_abcdefghijklmnopqrstuvwxyz_end_a";
        let chunk_b = "bravo_segment_unique_payload_0123456789_abcdefghijklmnopqrstuvwxyz_end_b";
        let chunk_c = "charlie_segment_unique_payload_0123456789_abcdefghijklmnopqrstuvwxyz_end_c";
        let original = format!(
            "{chunk_a}\n/* filler one for spacing */\n{chunk_b}\n/* filler two for spacing */\n{chunk_c}\n"
        );
        fs::write(root.path().join("orig.txt"), &original).unwrap();

        let (index, _staged) = build_fingerprints(
            root.path(),
            &[("orig".into(), PathBuf::from("orig.txt"))],
            &[],
        )
        .unwrap()
        .unwrap();

        // Place the three 64+ char chunks in a different order with unrelated code between them
        // so no contiguous 200-char run exists.
        let target = format!(
            "unrelated_prefix_code_here();\n{chunk_c}\ncompletely_different_middle_block_one();\n{chunk_a}\ncompletely_different_middle_block_two();\n{chunk_b}\nunrelated_suffix();\n"
        );
        fs::write(workspace.path().join("target.txt"), target).unwrap();

        let report = scan_target(workspace.path(), &[], &index, &[]).unwrap();
        assert_eq!(report.status, CopyScanStatus::Fail);
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.matches[0].kind, CopyScanMatchKind::Windows);
        assert_eq!(report.matches[0].target_path, "target.txt");
        assert_eq!(report.matches[0].original_path, "orig.txt");
        assert!(!report.matches[0].snippet.is_empty());
    }

    #[test]
    fn clean_reimplementation_passes() {
        let root = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        fs::write(root.path().join("invoice.py"), SAMPLE_ORIGINAL).unwrap();

        let (index, _staged) = build_fingerprints(
            root.path(),
            &[("invoice".into(), PathBuf::from("invoice.py"))],
            &[],
        )
        .unwrap()
        .unwrap();

        let clean_rust = "\
pub struct BillingSummary {
    pub net: u64,
    pub levy: u64,
    pub grand: u64,
}

pub fn summarize(entries: &[(u64, u64)], rate: f64, rebate: u64) -> BillingSummary {
    let gross: u64 = entries.iter().map(|(p, q)| p * q).sum();
    let net = gross.saturating_sub(rebate);
    let levy = ((net as f64) * rate).round() as u64;
    BillingSummary { net, levy, grand: net + levy }
}
";
        fs::write(workspace.path().join("billing.rs"), clean_rust).unwrap();

        let report = scan_target(workspace.path(), &[], &index, &[]).unwrap();
        assert_eq!(report.status, CopyScanStatus::Pass);
        assert!(report.matches.is_empty());
        assert!(report.reason.is_none());
    }

    #[test]
    fn binary_artifact_embedding_original_source_fails() {
        let root = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let artifact_dir = tempdir().unwrap();
        fs::write(root.path().join("invoice.py"), SAMPLE_ORIGINAL).unwrap();

        let (index, _staged) = build_fingerprints(
            root.path(),
            &[("invoice".into(), PathBuf::from("invoice.py"))],
            &[],
        )
        .unwrap()
        .unwrap();

        // Simulate a compiled shared library with ELF header, NUL bytes, and embedded source.
        let mut binary = Vec::new();
        binary.extend_from_slice(b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00");
        binary.extend_from_slice(&[0u8; 32]);
        binary.extend_from_slice(SAMPLE_ORIGINAL.as_bytes());
        binary.extend_from_slice(&[0u8, 0xff, 0xfe, 0x00, 0x01]);

        let artifact_path = artifact_dir.path().join("libtarget.so");
        fs::write(&artifact_path, &binary).unwrap();

        let report = scan_target(workspace.path(), &[artifact_path], &index, &[]).unwrap();
        assert_eq!(report.status, CopyScanStatus::Fail);
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.matches[0].target_path, "libtarget.so");
        assert_eq!(report.matches[0].original_path, "invoice.py");
        assert!(!report.matches[0].snippet.is_empty());
    }

    #[test]
    fn ignored_boilerplate_path_passes() {
        let root = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        fs::write(root.path().join("invoice.py"), SAMPLE_ORIGINAL).unwrap();

        let (index, _staged) = build_fingerprints(
            root.path(),
            &[("invoice".into(), PathBuf::from("invoice.py"))],
            &[],
        )
        .unwrap()
        .unwrap();

        fs::create_dir_all(workspace.path().join("shared/generated")).unwrap();
        fs::write(
            workspace.path().join("shared/generated/boilerplate.py"),
            SAMPLE_ORIGINAL,
        )
        .unwrap();

        // When every target file is ignored, nothing was scanned -> NotApplicable (never Pass).
        let all_ignored = scan_target(
            workspace.path(),
            &[],
            &index,
            &["shared/generated/".to_owned()],
        )
        .unwrap();
        assert_eq!(all_ignored.status, CopyScanStatus::NotApplicable);
        assert!(all_ignored.reason.is_some());

        // When a non-ignored clean target file is also present, the scan passes.
        fs::write(
            workspace.path().join("clean.rs"),
            "pub fn clean_impl(a: i64, b: i64) -> i64 { a.saturating_add(b) }\n",
        )
        .unwrap();
        let report = scan_target(
            workspace.path(),
            &[],
            &index,
            &["shared/generated/".to_owned()],
        )
        .unwrap();
        assert_eq!(report.status, CopyScanStatus::Pass);
        assert!(report.matches.is_empty());

        // Ignoring all original files also yields NotApplicable.
        let orig_ignored =
            scan_target(workspace.path(), &[], &index, &["invoice.py".to_owned()]).unwrap();
        assert_eq!(orig_ignored.status, CopyScanStatus::NotApplicable);
        assert!(orig_ignored.reason.is_some());
    }

    #[test]
    fn small_original_files_are_reported_and_all_small_is_not_applicable() {
        let root = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        fs::write(root.path().join("tiny.py"), "x = 1\n").unwrap();
        fs::write(workspace.path().join("target.py"), "x = 1\n").unwrap();

        let (index, _staged) = build_fingerprints(
            root.path(),
            &[("tiny".into(), PathBuf::from("tiny.py"))],
            &[],
        )
        .unwrap()
        .unwrap();

        let report = scan_target(workspace.path(), &[], &index, &[]).unwrap();
        assert_eq!(report.status, CopyScanStatus::NotApplicable);
        assert_eq!(report.too_small_files, vec!["tiny.py"]);
        assert!(report.reason.is_some());

        // When mixed with a scannable file, too_small_files is still reported on Pass.
        fs::write(root.path().join("invoice.py"), SAMPLE_ORIGINAL).unwrap();
        let (mixed_index, _staged) = build_fingerprints(
            root.path(),
            &[
                ("tiny".into(), PathBuf::from("tiny.py")),
                ("invoice".into(), PathBuf::from("invoice.py")),
            ],
            &[],
        )
        .unwrap()
        .unwrap();
        let mixed_report = scan_target(workspace.path(), &[], &mixed_index, &[]).unwrap();
        assert_eq!(mixed_report.status, CopyScanStatus::Pass);
        assert_eq!(mixed_report.too_small_files, vec!["tiny.py"]);
    }

    #[test]
    fn an_original_folder_counts_as_its_files_under_their_own_paths() {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/lib/cache")).unwrap();
        fs::write(root.path().join("src/invoice.py"), SAMPLE_ORIGINAL).unwrap();
        fs::write(root.path().join("src/lib/tiny.py"), "x = 1\n").unwrap();
        fs::write(root.path().join("src/lib/raw.bin"), [0xff; 200]).unwrap();
        fs::write(root.path().join("src/lib/cache/left"), SAMPLE_ORIGINAL).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("invoice.py", root.path().join("src/link")).unwrap();
        let build = |paths: &[&str]| {
            let files: Vec<_> = paths
                .iter()
                .map(|path| ((*path).to_owned(), PathBuf::from(path)))
                .collect();
            let built = build_fingerprints(root.path(), &files, &["cache".to_owned()]);
            built.unwrap().unwrap().0
        };
        let folder = build(&["src"]);
        let paths: Vec<_> = folder.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            ["src/invoice.py", "src/lib/raw.bin", "src/lib/tiny.py"]
        );
        // Naming a folder and naming its files is the same.
        assert_eq!(folder.digest(), build(&paths).digest());

        let workspace = tempdir().unwrap();
        fs::write(workspace.path().join("new.py"), SAMPLE_ORIGINAL).unwrap();
        let report = scan_target(workspace.path(), &[], &folder, &[]).unwrap();
        assert_eq!(report.matches[0].original_path, "src/invoice.py");
    }

    #[test]
    fn fingerprint_json_contains_no_raw_original_source() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("invoice.py"), SAMPLE_ORIGINAL).unwrap();

        let (_index, staged) = build_fingerprints(
            root.path(),
            &[("invoice".into(), PathBuf::from("invoice.py"))],
            &[],
        )
        .unwrap()
        .unwrap();

        let text = std::str::from_utf8(&staged.bytes).unwrap();
        assert!(!text.contains("compute_invoice_total"));
        assert!(!text.contains("subtotal_cents"));
        assert!(!text.contains("negative quantity"));
        assert!(!text.contains("discount_cents"));
    }

    #[test]
    fn empty_original_files_returns_none_and_helper_is_not_applicable() {
        let root = tempdir().unwrap();
        assert!(build_fingerprints(root.path(), &[], &[]).unwrap().is_none());
        let report = not_applicable_no_originals();
        assert_eq!(report.status, CopyScanStatus::NotApplicable);
        assert!(report.fingerprints_digest.is_none());
        assert!(report.reason.is_some());
    }
}
