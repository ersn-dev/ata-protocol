use std::{fs, path::PathBuf};

use ata_types::api::CopyScanMatchKind;
use tempfile::tempdir;

use super::{scan::MAX_SNIPPET_CHARS, *};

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

    let (index, _staged) =
        build_fingerprints(root.path(), &[("orig".into(), PathBuf::from("orig.txt"))])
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

    let (index, _staged) =
        build_fingerprints(root.path(), &[("tiny".into(), PathBuf::from("tiny.py"))])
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
    assert!(build_fingerprints(root.path(), &[]).unwrap().is_none());
    let report = not_applicable_no_originals();
    assert_eq!(report.status, CopyScanStatus::NotApplicable);
    assert!(report.fingerprints_digest.is_none());
    assert!(report.reason.is_some());
}
