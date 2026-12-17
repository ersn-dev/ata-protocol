//! File-tree helpers for tests that copy fixture projects.

use std::fs;
use std::path::Path;

/// Copy a directory tree, leaving out every entry named `lock` (a store's lock file).
/// Panics on any I/O error.
pub fn copy_dir_skipping_lock(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "lock" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_dir_skipping_lock(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}
