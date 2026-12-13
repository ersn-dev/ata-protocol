//! The manifest schema accepts every shipped tool manifest and refuses malformed ones.

use std::{fs, path::Path};

use ata_types::json::{parse_strict, serde_json::json};

fn validator() -> jsonschema::Validator {
    let schema = parse_strict(include_str!("../../../schemas/manifest.schema.json")).unwrap();
    jsonschema::options().build(&schema).unwrap()
}

#[test]
fn shipped_manifests_satisfy_the_manifest_schema() {
    let validator = validator();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut manifests: Vec<_> = fs::read_dir(root.join("tools"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("ata-tool.json"))
        .filter(|path| path.is_file())
        .collect();
    manifests.push(root.join("crates/testkit/fixtures/inc/ata-tool.json"));
    assert!(manifests.len() > 3);
    for path in manifests {
        let manifest = parse_strict(&fs::read_to_string(&path).unwrap()).unwrap();
        let errors: Vec<_> = validator
            .iter_errors(&manifest)
            .map(|err| err.to_string())
            .collect();
        assert!(errors.is_empty(), "{}: {errors:?}", path.display());
    }
}

#[test]
fn manifest_schema_refuses_unknown_members_and_the_draft_identifier() {
    let validator = validator();
    let calc = parse_strict(
        &fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/calc/ata-tool.json"),
        )
        .unwrap(),
    )
    .unwrap();
    for (member, value) in [
        ("schema", json!("urn:ata-protocol:schema:manifest:draft-0")),
        ("unexpected", json!(1)),
        (
            "operations",
            json!({"discover": {"mode": "own", "command": []}}),
        ),
    ] {
        let mut manifest = calc.clone();
        manifest[member] = value;
        assert!(!validator.is_valid(&manifest), "{member}");
    }
}
