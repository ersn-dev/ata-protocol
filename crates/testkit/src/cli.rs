//! Helpers for tests that run the `ata` binary and read its JSON output.

use std::process::Output;

use ata_types::json::{parse_strict, serde_json::Value};

/// Assert that a finished `ata` process exited with `expected`, showing both streams otherwise.
pub fn check_exit(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Parse one captured output stream as a single strict JSON document.
/// Panics with the stream text if it is not valid JSON.
pub fn read_json(bytes: &[u8]) -> Value {
    let text = std::str::from_utf8(bytes).unwrap();
    parse_strict(text.trim()).unwrap_or_else(|err| panic!("invalid JSON: {err}\n{text}"))
}
