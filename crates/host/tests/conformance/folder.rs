//! The folder digest vectors (tool protocol §2.1, §5.3), on folders made from them.

use std::{fs, path::Path};

use ata_host::folder::ProjectFile;
use ata_types::json::{digest, parse_strict, serde_json::Value as Json};

/// Make what a vector has at `path`; whether this system can.
fn make(path: &Path, node: &Json) -> bool {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if let Some(text) = node["text"].as_str() {
        fs::write(path, text).unwrap();
    } else if let Some(bytes) = node["bytes"].as_array() {
        let bytes = bytes.iter().map(|byte| byte.as_u64().unwrap() as u8);
        fs::write(path, bytes.collect::<Vec<_>>()).unwrap();
    } else if let Some(text) = node["link"].as_str() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(text, path).unwrap();
        #[cfg(not(unix))]
        {
            let _ = text;
            return false;
        }
    } else {
        fs::create_dir_all(path).unwrap();
    }
    true
}

#[test]
fn folder_digest_cases() {
    let cases = include_str!("../../../../conformance/folder/cases.json");
    let fixture = parse_strict(cases).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let project = tempfile::tempdir().unwrap();
        let folder = project.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let tree = case["tree"].as_object().unwrap();
        if !tree
            .iter()
            .all(|(path, node)| make(&folder.join(path), node))
        {
            continue;
        }
        let ignored_names = case["ignored_names"].as_array().unwrap().iter();
        let ignored_names: Vec<_> = ignored_names
            .map(|name| name.as_str().unwrap().to_owned())
            .collect();
        let bound = ProjectFile::find(project.path(), Path::new("folder")).unwrap();
        let computed = bound.digest(&ignored_names, &[]).unwrap();
        assert_eq!(computed, case["digest"], "{name}");
        assert_eq!(
            digest(case["canonical"].as_str().unwrap()),
            computed,
            "{name}"
        );
    }
}
