//! Target scan: matching target segments against a fingerprint index.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use ata_types::{
    api::{CopyScanMatch, CopyScanMatchKind, CopyScanReport, CopyScanStatus},
    json::digest,
};

use super::{
    fingerprints::{WINDOW_HASH_HEX_LEN, extract_segments},
    walk::{collect_candidates, is_ignored},
    *,
};

/// Maximum snippet length recorded in a [`CopyScanMatch`].
pub(super) const MAX_SNIPPET_CHARS: usize = 160;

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
