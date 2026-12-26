//! Target workspace and artifact scanning against a precomputed copy-scan fingerprint index.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use ata_types::api::{CopyScanMatch, CopyScanMatchKind, CopyScanReport, CopyScanStatus};

use crate::folder::slash_path;

use super::{
    BYTE_MIX, CONTIGUOUS_THRESHOLD, FingerprintIndex, ROLL_BASE, Segment, WINDOW_SIZE,
    WINDOWS_THRESHOLD, for_each_utf8_window,
    index::{FastU64Map, LookupTable, RollEntry, RollFilter},
    normalize_ascii_bytes, normalize_text, run_parallel, sha256_prefix_u64, slide_roll_ascii,
};

/// Directory names skipped while walking a target workspace.
const SKIPPED_DIRS: &[&str] = &[".git", ".ata", "__pycache__", "node_modules"];

/// Scan `workspace` and any additional `extra_artifacts` against a precomputed
/// [`FingerprintIndex`], skipping any paths matched by `ignore_paths`.
pub fn scan_target(
    workspace: &Path,
    extra_artifacts: &[PathBuf],
    index: &FingerprintIndex,
    ignore_paths: &[String],
) -> Result<CopyScanReport, String> {
    let report_digest = || (!index.digest.is_empty()).then(|| index.digest.clone());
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
            fingerprints_digest: report_digest(),
            reason: Some("no scannable original files (all too small)".into()),
            matches: Vec::new(),
            too_small_files,
        });
    }

    let ignored_orig: Vec<bool> = index
        .files
        .iter()
        .map(|file| is_ignored(&file.path, ignore_paths))
        .collect();

    if !index
        .files
        .iter()
        .enumerate()
        .any(|(idx, file)| !file.too_small && !ignored_orig[idx])
    {
        return Ok(CopyScanReport {
            status: CopyScanStatus::NotApplicable,
            fingerprints_digest: report_digest(),
            reason: Some("all scannable original files are ignored by copy_scan.ignore".into()),
            matches: Vec::new(),
            too_small_files,
        });
    }

    let candidates = collect_candidates(workspace, extra_artifacts)?;
    let total_candidates = candidates.len();
    let active_candidates: Vec<(String, PathBuf)> = candidates
        .into_iter()
        .filter(|(rel_path, _)| !is_ignored(rel_path, ignore_paths))
        .collect();

    if total_candidates > 0 && active_candidates.is_empty() {
        return Ok(CopyScanReport {
            status: CopyScanStatus::NotApplicable,
            fingerprints_digest: report_digest(),
            reason: Some("all target files are ignored by copy_scan.ignore".into()),
            matches: Vec::new(),
            too_small_files,
        });
    }

    let per_file = run_parallel(&active_candidates, |(rel_path, full_path)| {
        scan_file(rel_path, full_path, index, &ignored_orig)
    })?;
    let matches: Vec<CopyScanMatch> = per_file.into_iter().flatten().collect();

    if matches.is_empty() {
        Ok(CopyScanReport {
            status: CopyScanStatus::Pass,
            fingerprints_digest: report_digest(),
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
            fingerprints_digest: report_digest(),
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

fn scan_file(
    rel_path: &str,
    full_path: &Path,
    index: &FingerprintIndex,
    ignored_orig: &[bool],
) -> Result<Vec<CopyScanMatch>, String> {
    let bytes = fs::read(full_path).map_err(|err| format!("{}: {err}", full_path.display()))?;
    if bytes.len() < WINDOW_SIZE {
        return Ok(Vec::new());
    }
    let segments = extract_segments(&bytes);
    if segments.is_empty() {
        return Ok(Vec::new());
    }
    let mut matches = Vec::new();
    scan_segments(rel_path, &segments, index, ignored_orig, &mut matches);
    Ok(matches)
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
    let mut seen_paths = HashSet::new();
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
    seen_paths: &mut HashSet<PathBuf>,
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
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map(slash_path)
                .unwrap_or_else(|_| slash_path(&path));
            out.push((rel, path));
        }
    }
    Ok(())
}

fn extract_segments(bytes: &[u8]) -> Vec<Segment> {
    if bytes.len() < WINDOW_SIZE {
        return Vec::new();
    }
    if !bytes.contains(&0)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let norm = normalize_text(text);
        return if norm.char_len() >= WINDOW_SIZE {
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
                    let norm = normalize_ascii_bytes(&bytes[s..idx]);
                    if norm.len() >= WINDOW_SIZE {
                        segments.push(Segment::Ascii(norm));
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
        let norm = normalize_ascii_bytes(&bytes[s..]);
        if norm.len() >= WINDOW_SIZE {
            segments.push(Segment::Ascii(norm));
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
    segments: &[Segment],
    index: &FingerprintIndex,
    ignored_orig: &[bool],
    matches: &mut Vec<CopyScanMatch>,
) {
    let mut hits_by_file: BTreeMap<usize, Vec<WindowHit>> = BTreeMap::new();

    match &index.lookup {
        LookupTable::Rolling { filter, by_roll } => {
            for (seg_idx, seg) in segments.iter().enumerate() {
                if seg.char_len() < WINDOW_SIZE {
                    continue;
                }
                match seg {
                    Segment::Ascii(bytes) => scan_ascii_rolling(
                        seg_idx,
                        bytes,
                        filter,
                        by_roll,
                        ignored_orig,
                        &mut hits_by_file,
                    ),
                    Segment::Utf8 { text, .. } => {
                        for_each_utf8_window(text, |pos, roll, slice| {
                            if filter.might_contain(roll) {
                                confirm_rolling_hit(
                                    roll,
                                    slice,
                                    seg_idx,
                                    pos,
                                    by_roll,
                                    ignored_orig,
                                    &mut hits_by_file,
                                );
                            }
                        });
                    }
                }
            }
        }
        LookupTable::ShaOnly { by_sha } => {
            for (seg_idx, seg) in segments.iter().enumerate() {
                if seg.char_len() < WINDOW_SIZE {
                    continue;
                }
                match seg {
                    Segment::Ascii(bytes) => {
                        let last_start = bytes.len() - WINDOW_SIZE;
                        for target_pos in 0..=last_start {
                            record_sha_hit(
                                &bytes[target_pos..target_pos + WINDOW_SIZE],
                                seg_idx,
                                target_pos,
                                by_sha,
                                ignored_orig,
                                &mut hits_by_file,
                            );
                        }
                    }
                    Segment::Utf8 { text, .. } => {
                        for_each_utf8_window(text, |target_pos, _roll, slice| {
                            record_sha_hit(
                                slice,
                                seg_idx,
                                target_pos,
                                by_sha,
                                ignored_orig,
                                &mut hits_by_file,
                            );
                        });
                    }
                }
            }
        }
    }

    for (file_idx, mut hits) in hits_by_file {
        let original_path = &index.files[file_idx].path;

        if let Some((seg_idx, start_pos, end_pos)) = find_contiguous_match(&hits) {
            let snippet = segments[seg_idx].snippet(start_pos, end_pos + WINDOW_SIZE - start_pos);
            matches.push(CopyScanMatch {
                target_path: target_path.to_owned(),
                original_path: original_path.clone(),
                snippet,
                kind: CopyScanMatchKind::Contiguous,
            });
            continue;
        }

        if let Some((seg_idx, first_pos)) = find_windows_match(&mut hits) {
            let snippet = segments[seg_idx].snippet(first_pos, WINDOW_SIZE);
            matches.push(CopyScanMatch {
                target_path: target_path.to_owned(),
                original_path: original_path.clone(),
                snippet,
                kind: CopyScanMatchKind::Windows,
            });
        }
    }
}

#[cold]
fn confirm_rolling_hit(
    roll: u64,
    window_utf8: &[u8],
    seg_idx: usize,
    target_pos: usize,
    by_roll: &FastU64Map<Vec<RollEntry>>,
    ignored_orig: &[bool],
    hits_by_file: &mut BTreeMap<usize, Vec<WindowHit>>,
) {
    let Some(entries) = by_roll.get(&roll) else {
        return;
    };
    let sha = sha256_prefix_u64(window_utf8);
    for entry in entries {
        if entry.sha256 == sha && !ignored_orig[entry.file_idx] {
            hits_by_file
                .entry(entry.file_idx)
                .or_default()
                .push(WindowHit {
                    seg_idx,
                    target_pos,
                    orig_offset: entry.orig_offset,
                });
        }
    }
}

fn record_sha_hit(
    window_utf8: &[u8],
    seg_idx: usize,
    target_pos: usize,
    by_sha: &FastU64Map<Vec<(usize, usize)>>,
    ignored_orig: &[bool],
    hits_by_file: &mut BTreeMap<usize, Vec<WindowHit>>,
) {
    let sha = sha256_prefix_u64(window_utf8);
    if let Some(entries) = by_sha.get(&sha) {
        for &(file_idx, orig_offset) in entries {
            if !ignored_orig[file_idx] {
                hits_by_file.entry(file_idx).or_default().push(WindowHit {
                    seg_idx,
                    target_pos,
                    orig_offset,
                });
            }
        }
    }
}

fn scan_ascii_rolling(
    seg_idx: usize,
    bytes: &[u8],
    filter: &RollFilter,
    by_roll: &FastU64Map<Vec<RollEntry>>,
    ignored_orig: &[bool],
    hits_by_file: &mut BTreeMap<usize, Vec<WindowHit>>,
) {
    let mut roll = 0u64;
    for &b in &bytes[..WINDOW_SIZE] {
        roll = roll
            .wrapping_mul(ROLL_BASE)
            .wrapping_add(BYTE_MIX[b as usize]);
    }
    let last_start = bytes.len() - WINDOW_SIZE;
    let mut pos = 0usize;
    loop {
        if filter.might_contain(roll) {
            confirm_rolling_hit(
                roll,
                &bytes[pos..pos + WINDOW_SIZE],
                seg_idx,
                pos,
                by_roll,
                ignored_orig,
                hits_by_file,
            );
        }
        if pos == last_start {
            break;
        }
        roll = slide_roll_ascii(roll, bytes[pos], bytes[pos + WINDOW_SIZE]);
        pos += 1;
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
