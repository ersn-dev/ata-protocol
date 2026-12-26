//! Copy scan contract: fingerprinting, scanning text/binary/folder targets, ignores,
//! multi-byte UTF-8, deterministic parallel scans, and legacy `:0` index compatibility.

use std::{fs, path::PathBuf};

use ata_host::copy_scan::{
    self, FingerprintIndex, WINDOW_SIZE, build_fingerprints, build_index,
    not_applicable_no_originals, scan_target,
};
use ata_types::{
    api::{CopyScanMatchKind, CopyScanStatus},
    json::{canonical_json, digest, serde_json::json},
};
use tempfile::tempdir;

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
    assert!(report.matches[0].snippet.chars().count() <= 160);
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
    assert!(build_index(root.path(), &[], &[]).unwrap().is_none());
    let report = not_applicable_no_originals();
    assert_eq!(report.status, CopyScanStatus::NotApplicable);
    assert!(report.fingerprints_digest.is_none());
    assert!(report.reason.is_some());
}

#[test]
fn multibyte_utf8_and_unicode_whitespace_match_accurately() {
    let root = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let orig_utf8 = "\
def hesapla_fatura_toplamı(kalemler, vergi_oranı, indirim_kuruş):
    # Türkçe açıklamalar ve çok baytlı karakterler: çğıöşü ÇĞIÖŞÜ 日本語 🚀
    ara_toplam = 0
    for kalem in kalemler:
        birim_fiyat = kalem['birim_fiyat_kuruş']
        miktar = kalem['miktar']
        if miktar < 0 or birim_fiyat < 0:
            raise ValueError('negatif miktar veya fiyat kabul edilmez: geçersiz değer')
        ara_toplam += birim_fiyat * miktar
    indirimli = max(0, ara_toplam - indirim_kuruş)
    return indirimli + int(round(indirimli * vergi_oranı))
";
    fs::write(root.path().join("fatura.py"), orig_utf8).unwrap();

    let (index, staged) = build_fingerprints(
        root.path(),
        &[("fatura".into(), PathBuf::from("fatura.py"))],
        &[],
    )
    .unwrap()
    .unwrap();
    let parsed = FingerprintIndex::parse(std::str::from_utf8(&staged.bytes).unwrap()).unwrap();
    assert_eq!(parsed.digest(), index.digest());

    // Replace spaces with NBSP (\u{00A0}) and em-space (\u{2003}) runs.
    let reformatted = orig_utf8.replace(' ', "\u{00A0}\u{2003}");
    fs::write(workspace.path().join("kopya.py"), reformatted).unwrap();

    let report = scan_target(workspace.path(), &[], &parsed, &[]).unwrap();
    assert_eq!(report.status, CopyScanStatus::Fail);
    assert_eq!(report.matches.len(), 1);
    assert_eq!(report.matches[0].kind, CopyScanMatchKind::Contiguous);
    assert_eq!(report.matches[0].original_path, "fatura.py");
    assert!(report.matches[0].snippet.chars().count() <= 160);
}

#[test]
fn legacy_v0_fingerprint_index_remains_parseable_and_scannable() {
    let workspace = tempdir().unwrap();
    let normalized: Vec<char> = SAMPLE_ORIGINAL
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    let last_start = normalized.len() - WINDOW_SIZE;
    let mut windows = Vec::new();
    let mut offset = 0usize;
    while offset <= last_start {
        let win: String = normalized[offset..offset + WINDOW_SIZE].iter().collect();
        let full = digest(win.as_bytes());
        let short = &full["sha256:".len().."sha256:".len() + 16];
        windows.push(json!([offset, short]));
        offset += 8;
    }
    let v0_doc = json!({
        "schema": "urn:ata-protocol:schema:copy-scan-fingerprints:0",
        "window_size": WINDOW_SIZE,
        "files": [{
            "path": "src/invoice.py",
            "too_small": false,
            "windows": windows,
        }],
    });
    let v0_text = canonical_json(&v0_doc).unwrap();
    let v0_index = FingerprintIndex::parse(&v0_text).unwrap();
    assert_eq!(v0_index.digest(), digest(&v0_text));

    fs::write(workspace.path().join("copy.py"), SAMPLE_ORIGINAL).unwrap();
    let report = scan_target(workspace.path(), &[], &v0_index, &[]).unwrap();
    assert_eq!(report.status, CopyScanStatus::Fail);
    assert_eq!(report.matches.len(), 1);
    assert_eq!(report.matches[0].kind, CopyScanMatchKind::Contiguous);
    assert_eq!(report.matches[0].original_path, "src/invoice.py");
    assert_eq!(report.matches[0].target_path, "copy.py");
}

#[test]
fn parallel_scan_across_many_files_is_deterministic_and_finds_artifact_folder_copies() {
    let root = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let orig_dir = root.path().join("orig");
    fs::create_dir_all(&orig_dir).unwrap();
    for i in 0..10 {
        let mut content = String::new();
        for line in 0..10 {
            content.push_str(&format!(
                "def handler_mod_{i:02}_step_{line:02}(arg_{i}_{line}): return arg_{i}_{line} * {i} + {line}\n"
            ));
        }
        fs::write(orig_dir.join(format!("mod_{i:02}.py")), content).unwrap();
    }

    // Exercise parallel build_index as well as build_fingerprints.
    let index = build_index(root.path(), &[("orig".into(), PathBuf::from("orig"))], &[])
        .unwrap()
        .unwrap();
    assert!(index.digest().is_empty());

    // Create 32 files inside node_modules (passed via extra_artifacts, bypassing SKIPPED_DIRS),
    // with copies planted at specific indices.
    let nm = workspace.path().join("node_modules");
    fs::create_dir_all(&nm).unwrap();
    let mut extras = Vec::new();
    for i in 0..32 {
        let path = nm.join(format!("pkg_{i:02}.js"));
        let body = if i == 5 {
            fs::read_to_string(orig_dir.join("mod_02.py")).unwrap()
        } else if i == 23 {
            fs::read_to_string(orig_dir.join("mod_07.py")).unwrap()
        } else {
            format!(
                "export const pkg_{i} = 'completely_independent_package_code_{i:04}_padding_text_abcdef0123456789';\n"
            )
        };
        fs::write(&path, body).unwrap();
        extras.push(path);
    }

    let first = copy_scan::scan_target(workspace.path(), &extras, &index, &[]).unwrap();
    assert_eq!(first.status, CopyScanStatus::Fail);
    assert_eq!(first.fingerprints_digest, None);
    assert_eq!(first.matches.len(), 2);
    assert_eq!(first.matches[0].target_path, "node_modules/pkg_05.js");
    assert_eq!(first.matches[0].original_path, "orig/mod_02.py");
    assert_eq!(first.matches[1].target_path, "node_modules/pkg_23.js");
    assert_eq!(first.matches[1].original_path, "orig/mod_07.py");

    // Repeated runs produce identical match ordering.
    for _ in 0..3 {
        let again = copy_scan::scan_target(workspace.path(), &extras, &index, &[]).unwrap();
        assert_eq!(again.matches, first.matches);
    }
}

#[test]
fn parse_rejects_malformed_and_mismatched_fingerprint_documents() {
    let valid_hex = "0123456789abcdef";

    // Unsupported schema
    let bad_schema = json!({
        "schema": "urn:ata-protocol:schema:copy-scan-fingerprints:99",
        "window_size": WINDOW_SIZE,
        "files": [],
    });
    assert!(FingerprintIndex::parse(&canonical_json(&bad_schema).unwrap()).is_err());

    // Wrong window_size
    let bad_size = json!({
        "schema": copy_scan::FINGERPRINTS_SCHEMA,
        "window_size": 32,
        "files": [],
    });
    assert!(FingerprintIndex::parse(&canonical_json(&bad_size).unwrap()).is_err());

    // Duplicate JSON keys
    let dup_keys = format!(
        r#"{{"files":[],"schema":"{}","schema":"{}","window_size":{}}}"#,
        copy_scan::FINGERPRINTS_SCHEMA,
        copy_scan::FINGERPRINTS_SCHEMA,
        WINDOW_SIZE
    );
    assert!(FingerprintIndex::parse(&dup_keys).is_err());

    // too_small: true with non-empty windows
    let small_with_windows = json!({
        "schema": copy_scan::FINGERPRINTS_SCHEMA,
        "window_size": WINDOW_SIZE,
        "files": [{
            "path": "a.py",
            "too_small": true,
            "windows": [[0, valid_hex, valid_hex]],
        }],
    });
    assert!(FingerprintIndex::parse(&canonical_json(&small_with_windows).unwrap()).is_err());

    // Arity mismatch: :1 with 2-tuple, :0 with 3-tuple
    let v1_two_tuple = json!({
        "schema": copy_scan::FINGERPRINTS_SCHEMA,
        "window_size": WINDOW_SIZE,
        "files": [{
            "path": "a.py",
            "too_small": false,
            "windows": [[0, valid_hex]],
        }],
    });
    assert!(FingerprintIndex::parse(&canonical_json(&v1_two_tuple).unwrap()).is_err());

    let v0_three_tuple = json!({
        "schema": "urn:ata-protocol:schema:copy-scan-fingerprints:0",
        "window_size": WINDOW_SIZE,
        "files": [{
            "path": "a.py",
            "too_small": false,
            "windows": [[0, valid_hex, valid_hex]],
        }],
    });
    assert!(FingerprintIndex::parse(&canonical_json(&v0_three_tuple).unwrap()).is_err());

    // Invalid window hashes: uppercase hex, wrong length, non-hex
    for bad_hash in ["0123456789ABCDEF", "0123456789abcde", "0123456789abcdeg"] {
        let doc = json!({
            "schema": copy_scan::FINGERPRINTS_SCHEMA,
            "window_size": WINDOW_SIZE,
            "files": [{
                "path": "a.py",
                "too_small": false,
                "windows": [[0, bad_hash, valid_hex]],
            }],
        });
        assert!(
            FingerprintIndex::parse(&canonical_json(&doc).unwrap()).is_err(),
            "accepted bad roll hash {bad_hash:?}"
        );
        let doc_sha = json!({
            "schema": copy_scan::FINGERPRINTS_SCHEMA,
            "window_size": WINDOW_SIZE,
            "files": [{
                "path": "a.py",
                "too_small": false,
                "windows": [[0, valid_hex, bad_hash]],
            }],
        });
        assert!(
            FingerprintIndex::parse(&canonical_json(&doc_sha).unwrap()).is_err(),
            "accepted bad sha hash {bad_hash:?}"
        );
    }
}

#[test]
fn window_size_and_sparse_tail_boundaries_hold_for_ascii_and_utf8() {
    let root = tempdir().unwrap();
    let workspace = tempdir().unwrap();

    // 63 chars -> too_small; 64 chars -> scannable (both ASCII and multi-byte UTF-8).
    let ascii_63: String = (0..63).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    let ascii_64 = format!("{ascii_63}Z");
    let utf8_63: String = "ç".repeat(63);
    let utf8_64 = format!("{utf8_63}ğ");

    fs::write(root.path().join("a63.txt"), &ascii_63).unwrap();
    fs::write(root.path().join("a64.txt"), &ascii_64).unwrap();
    fs::write(root.path().join("u63.txt"), &utf8_63).unwrap();
    fs::write(root.path().join("u64.txt"), &utf8_64).unwrap();

    let (idx, _) = build_fingerprints(
        root.path(),
        &[
            ("a63".into(), PathBuf::from("a63.txt")),
            ("a64".into(), PathBuf::from("a64.txt")),
            ("u63".into(), PathBuf::from("u63.txt")),
            ("u64".into(), PathBuf::from("u64.txt")),
        ],
        &[],
    )
    .unwrap()
    .unwrap();
    let clean = scan_target(workspace.path(), &[], &idx, &[]).unwrap();
    assert_eq!(clean.status, CopyScanStatus::Pass);
    assert_eq!(clean.too_small_files, vec!["a63.txt", "u63.txt"]);

    // >512 chars (sparse stride 8) whose last_start is not a multiple of 8 (523 - 64 = 459, 459 % 8 == 3):
    // copying the exact final 64 chars three times (with non-overlapping padding) must match
    // because the tail window at last_start is explicitly indexed.
    let sparse_ascii: String = (0..523)
        .map(|i| match i % 5 {
            0 => (b'a' + (i % 26) as u8) as char,
            1 => (b'A' + ((i * 3) % 26) as u8) as char,
            2 => (b'0' + (i % 10) as u8) as char,
            3 => '_',
            _ => (b'a' + ((i * 7) % 26) as u8) as char,
        })
        .collect();
    let tail_ascii = &sparse_ascii[sparse_ascii.len() - WINDOW_SIZE..];

    let sparse_utf8: String = (0..523)
        .map(|i| match i % 4 {
            0 => 'ç',
            1 => (b'a' + ((i * 5) % 26) as u8) as char,
            2 => 'ğ',
            _ => (b'0' + (i % 10) as u8) as char,
        })
        .collect();
    let tail_utf8: String = sparse_utf8
        .chars()
        .skip(523 - WINDOW_SIZE)
        .take(WINDOW_SIZE)
        .collect();

    fs::write(root.path().join("sparse_ascii.txt"), &sparse_ascii).unwrap();
    fs::write(root.path().join("sparse_utf8.txt"), &sparse_utf8).unwrap();
    let (sparse_idx, _) = build_fingerprints(
        root.path(),
        &[
            ("sa".into(), PathBuf::from("sparse_ascii.txt")),
            ("su".into(), PathBuf::from("sparse_utf8.txt")),
        ],
        &[],
    )
    .unwrap()
    .unwrap();

    let target_body = format!(
        "sep1 {tail_ascii} sep2 {tail_ascii} sep3 {tail_ascii} sep4\n\
         sep5 {tail_utf8} sep6 {tail_utf8} sep7 {tail_utf8} sep8\n"
    );
    fs::write(workspace.path().join("tails.txt"), target_body).unwrap();

    let report = scan_target(workspace.path(), &[], &sparse_idx, &[]).unwrap();
    assert_eq!(report.status, CopyScanStatus::Fail);
    assert_eq!(report.matches.len(), 2);
    assert_eq!(report.matches[0].original_path, "sparse_ascii.txt");
    assert_eq!(report.matches[0].kind, CopyScanMatchKind::Windows);
    assert_eq!(report.matches[1].original_path, "sparse_utf8.txt");
    assert_eq!(report.matches[1].kind, CopyScanMatchKind::Windows);
}
