//! Precomputed whitespace-normalized chunk fingerprint copy scan (index building and target scanning).

mod index;
mod scan;

use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

pub use index::{FingerprintIndex, build_fingerprints, build_index};
pub use scan::{not_applicable_no_originals, scan_target};

/// Canonical JSON schema identifier for precomputed copy-scan fingerprint indexes.
pub const FINGERPRINTS_SCHEMA: &str = "urn:ata-protocol:schema:copy-scan-fingerprints:1";

/// Legacy fingerprint index schema still accepted when reading existing stored objects.
const LEGACY_FINGERPRINTS_SCHEMA: &str = "urn:ata-protocol:schema:copy-scan-fingerprints:0";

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

/// Truncated SHA-256 hex length per window hash (64-bit prefix).
const WINDOW_HASH_HEX_LEN: usize = 16;

/// Maximum snippet length recorded in a [`ata_types::api::CopyScanMatch`].
const MAX_SNIPPET_CHARS: usize = 160;

/// Odd multiplier for the 64-bit polynomial rolling hash over normalized characters.
const ROLL_BASE: u64 = 0x517c_c1b7_2722_0a95;

/// `ROLL_BASE^WINDOW_SIZE (mod 2^64)` used to remove the outgoing character in O(1).
const ROLL_POW_WINDOW: u64 = ROLL_BASE.wrapping_pow(WINDOW_SIZE as u32);

/// SplitMix64 mixing function mapping a Unicode scalar value to a uniform 64-bit token.
const fn mix_codepoint(code: u32) -> u64 {
    let mut z = (code as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[inline(always)]
const fn mix_char(ch: char) -> u64 {
    let code = ch as u32;
    if code < 256 {
        BYTE_MIX[code as usize]
    } else {
        mix_codepoint(code)
    }
}

/// Precomputed `mix_codepoint` table for all byte values (256 entries eliminate bounds checks).
const BYTE_MIX: [u64; 256] = {
    let mut table = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = mix_codepoint(i as u32);
        i += 1;
    }
    table
};

/// Precomputed `mix_codepoint(b) * ROLL_BASE^WINDOW_SIZE` table for O(1) ASCII window slides.
const BYTE_OUT: [u64; 256] = {
    let mut table = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = BYTE_MIX[i].wrapping_mul(ROLL_POW_WINDOW);
        i += 1;
    }
    table
};

#[inline(always)]
const fn slide_roll_char(roll: u64, out_ch: char, in_ch: char) -> u64 {
    roll.wrapping_mul(ROLL_BASE)
        .wrapping_add(mix_char(in_ch))
        .wrapping_sub(mix_char(out_ch).wrapping_mul(ROLL_POW_WINDOW))
}

#[inline(always)]
const fn slide_roll_ascii(roll: u64, out_b: u8, in_b: u8) -> u64 {
    roll.wrapping_mul(ROLL_BASE)
        .wrapping_add(BYTE_MIX[in_b as usize])
        .wrapping_sub(BYTE_OUT[out_b as usize])
}

#[inline]
fn sha256_prefix_u64(window_utf8: &[u8]) -> u64 {
    let sum = ata_types::json::digest_bytes(window_utf8);
    u64::from_be_bytes([
        sum[0], sum[1], sum[2], sum[3], sum[4], sum[5], sum[6], sum[7],
    ])
}

/// Normalized text segment: ASCII fast path (1 byte per char) or multi-byte UTF-8.
enum Segment {
    Ascii(Vec<u8>),
    Utf8 { text: String, char_len: usize },
}

impl Segment {
    fn char_len(&self) -> usize {
        match self {
            Self::Ascii(bytes) => bytes.len(),
            Self::Utf8 { char_len, .. } => *char_len,
        }
    }

    fn snippet(&self, start_char: usize, len_chars: usize) -> String {
        match self {
            Self::Ascii(bytes) => {
                if len_chars <= MAX_SNIPPET_CHARS {
                    String::from_utf8(bytes[start_char..start_char + len_chars].to_vec())
                        .expect("ASCII segment is valid UTF-8")
                } else {
                    let mut out = String::with_capacity(MAX_SNIPPET_CHARS);
                    out.push_str(
                        std::str::from_utf8(&bytes[start_char..start_char + MAX_SNIPPET_CHARS - 3])
                            .expect("ASCII segment is valid UTF-8"),
                    );
                    out.push_str("...");
                    out
                }
            }
            Self::Utf8 { text, .. } => {
                if len_chars <= MAX_SNIPPET_CHARS {
                    text.chars().skip(start_char).take(len_chars).collect()
                } else {
                    let mut out: String = text
                        .chars()
                        .skip(start_char)
                        .take(MAX_SNIPPET_CHARS - 3)
                        .collect();
                    out.push_str("...");
                    out
                }
            }
        }
    }
}

/// Matches `char::is_whitespace` for ASCII bytes (including VT `0x0B`, which `u8::is_ascii_whitespace` omits).
#[inline(always)]
fn is_ascii_unicode_whitespace(b: u8) -> bool {
    b == b' ' || (0x09..=0x0D).contains(&b)
}

fn normalize_ascii_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut pending_space = false;
    for &b in bytes {
        if is_ascii_unicode_whitespace(b) {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(b' ');
                pending_space = false;
            }
            out.push(b);
        }
    }
    out
}

/// Collapse contiguous Unicode whitespace runs into a single ASCII space and trim ends.
fn normalize_text(text: &str) -> Segment {
    if text.is_ascii() {
        return Segment::Ascii(normalize_ascii_bytes(text.as_bytes()));
    }
    let mut out = String::with_capacity(text.len());
    let mut char_len = 0usize;
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if char_len > 0 {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                char_len += 1;
                pending_space = false;
            }
            out.push(ch);
            char_len += 1;
        }
    }
    Segment::Utf8 {
        text: out,
        char_len,
    }
}

/// Iterate every `WINDOW_SIZE`-char window of a normalized UTF-8 string with its rolling hash
/// and exact UTF-8 byte slice. Caller guarantees `text` has at least `WINDOW_SIZE` chars.
#[inline]
fn for_each_utf8_window(text: &str, mut visit: impl FnMut(usize, u64, &[u8])) {
    let mut head = text.char_indices();
    let mut tail = text.char_indices();
    let mut roll = 0u64;
    let mut end_byte = 0usize;
    for _ in 0..WINDOW_SIZE {
        let (idx, ch) = head.next().expect("segment has at least WINDOW_SIZE chars");
        roll = roll.wrapping_mul(ROLL_BASE).wrapping_add(mix_char(ch));
        end_byte = idx + ch.len_utf8();
    }
    let mut start_byte = 0usize;
    let mut pos = 0usize;
    loop {
        visit(pos, roll, &text.as_bytes()[start_byte..end_byte]);
        let Some((in_idx, in_ch)) = head.next() else {
            break;
        };
        let (_, out_ch) = tail.next().expect("tail trails head by WINDOW_SIZE");
        start_byte += out_ch.len_utf8();
        end_byte = in_idx + in_ch.len_utf8();
        roll = slide_roll_char(roll, out_ch, in_ch);
        pos += 1;
    }
}

fn worker_count(items: usize) -> usize {
    if items < 8 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(items)
}

/// Process `items` across scoped worker threads, returning results in original index order
/// and propagating the lowest-index error deterministically.
fn run_parallel<T: Sync, R: Send>(
    items: &[T],
    work: impl Fn(&T) -> Result<R, String> + Sync,
) -> Result<Vec<R>, String> {
    let workers = worker_count(items.len());
    if workers <= 1 {
        return items.iter().map(work).collect();
    }

    let next_idx = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let first_err: Mutex<Option<(usize, String)>> = Mutex::new(None);
    let mut per_worker: Vec<Vec<(usize, R)>> = (0..workers).map(|_| Vec::new()).collect();

    std::thread::scope(|scope| {
        for slot in &mut per_worker {
            scope.spawn(|| {
                loop {
                    if failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(idx) else {
                        break;
                    };
                    match work(item) {
                        Ok(value) => slot.push((idx, value)),
                        Err(err) => {
                            failed.store(true, Ordering::Relaxed);
                            let mut guard =
                                first_err.lock().unwrap_or_else(PoisonError::into_inner);
                            if guard.as_ref().is_none_or(|(prev, _)| idx < *prev) {
                                *guard = Some((idx, err));
                            }
                            break;
                        }
                    }
                }
            });
        }
    });

    if let Some((_, err)) = first_err
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
    {
        return Err(err);
    }

    let mut collected: Vec<(usize, R)> = per_worker.into_iter().flatten().collect();
    collected.sort_unstable_by_key(|(idx, _)| *idx);
    Ok(collected.into_iter().map(|(_, value)| value).collect())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use ata_types::json::{canonical_json, parse_strict};
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn ascii_whitespace_matches_char_is_whitespace() {
        for b in 0u8..128 {
            assert_eq!(
                is_ascii_unicode_whitespace(b),
                char::from(b).is_whitespace(),
                "mismatch at byte {b:#04x}"
            );
        }
    }

    #[test]
    fn rolling_hash_slide_matches_direct_computation_ascii_and_utf8() {
        let ascii =
            "abcdefghijklmnopqrstuvwxyz0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()-+=[]{}";
        let chars: Vec<char> = ascii.chars().collect();
        let bytes = ascii.as_bytes();
        let mut roll = 0u64;
        for &b in &bytes[..WINDOW_SIZE] {
            roll = roll
                .wrapping_mul(ROLL_BASE)
                .wrapping_add(BYTE_MIX[b as usize]);
        }
        for pos in 0..=(chars.len() - WINDOW_SIZE) {
            let mut expected = 0u64;
            for &ch in &chars[pos..pos + WINDOW_SIZE] {
                expected = expected.wrapping_mul(ROLL_BASE).wrapping_add(mix_char(ch));
            }
            assert_eq!(roll, expected, "ascii mismatch at {pos}");
            if pos + WINDOW_SIZE < bytes.len() {
                roll = slide_roll_ascii(roll, bytes[pos], bytes[pos + WINDOW_SIZE]);
            }
        }

        let utf8 = "çğıöşüÇĞIÖŞÜαβγδεζηθικλμνξοπρστυφχψω漢字仮名🚀✨🔥🧪0123456789_abcdefghijklmnopqrstuvwxyz";
        let uchars: Vec<char> = utf8.chars().collect();
        for_each_utf8_window(utf8, |pos, uroll, slice| {
            let mut expected = 0u64;
            let expected_str: String = uchars[pos..pos + WINDOW_SIZE].iter().collect();
            for &ch in &uchars[pos..pos + WINDOW_SIZE] {
                expected = expected.wrapping_mul(ROLL_BASE).wrapping_add(mix_char(ch));
            }
            assert_eq!(uroll, expected, "utf8 roll mismatch at {pos}");
            assert_eq!(
                slice,
                expected_str.as_bytes(),
                "utf8 slice mismatch at {pos}"
            );
        });
    }

    #[test]
    fn direct_canonical_writer_matches_canonical_json_exactly() {
        let files = vec![
            index::FileFingerprints {
                path: "src/\"quoted\"\t\\çğ.py".into(),
                too_small: false,
                windows: vec![
                    index::WindowRecord {
                        offset: 0,
                        roll: Some(0x0123_4567_89ab_cdef),
                        sha256: 0xfedc_ba98_7654_3210,
                    },
                    index::WindowRecord {
                        offset: 8,
                        roll: Some(0),
                        sha256: u64::MAX,
                    },
                ],
            },
            index::FileFingerprints {
                path: "src/tiny.py".into(),
                too_small: true,
                windows: Vec::new(),
            },
        ];

        let direct = index::format_canonical_fingerprints(&files).unwrap();
        let reparsed = parse_strict(&direct).unwrap();
        let canonical = canonical_json(&reparsed).unwrap();
        assert_eq!(direct, canonical);
    }

    #[test]
    fn an_original_folder_counts_as_its_files_under_their_own_paths() {
        let sample = "\
def compute_invoice_total(line_items, tax_rate, discount_cents):
    subtotal_cents = 0
    for item in line_items:
        unit_price = item['unit_price_cents']
        quantity = item['quantity']
        if quantity < 0 or unit_price < 0:
            raise ValueError('negative quantity or price is not allowed')
        subtotal_cents += unit_price * quantity
    discounted = max(0, subtotal_cents - discount_cents)
    return discounted + int(round(discounted * tax_rate))
";
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/lib/cache")).unwrap();
        fs::write(root.path().join("src/invoice.py"), sample).unwrap();
        fs::write(root.path().join("src/lib/tiny.py"), "x = 1\n").unwrap();
        fs::write(root.path().join("src/lib/raw.bin"), [0xff; 200]).unwrap();
        fs::write(root.path().join("src/lib/cache/left"), sample).unwrap();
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
        let paths: Vec<_> = folder.file_paths().collect();
        assert_eq!(
            paths,
            ["src/invoice.py", "src/lib/raw.bin", "src/lib/tiny.py"]
        );
        // Naming a folder and naming its files is the same.
        assert_eq!(folder.digest(), build(&paths).digest());

        let workspace = tempdir().unwrap();
        fs::write(workspace.path().join("new.py"), sample).unwrap();
        let report = scan_target(workspace.path(), &[], &folder, &[]).unwrap();
        assert_eq!(report.matches[0].original_path, "src/invoice.py");
    }

    #[test]
    fn run_parallel_preserves_order_and_lowest_index_error() {
        assert_eq!(
            run_parallel::<usize, usize>(&[], |x| Ok(*x)).unwrap(),
            Vec::<usize>::new()
        );
        for len in [7usize, 8, 32] {
            let items: Vec<usize> = (0..len).collect();
            let doubled = run_parallel(&items, |x| Ok(x * 2)).unwrap();
            let expected: Vec<usize> = items.iter().map(|x| x * 2).collect();
            assert_eq!(doubled, expected);

            let err = run_parallel(&items, |&x| {
                if x == 3 || x == len - 1 {
                    Err(format!("boom at {x}"))
                } else {
                    Ok(x)
                }
            })
            .unwrap_err();
            assert_eq!(err, "boom at 3");
        }
    }
}
