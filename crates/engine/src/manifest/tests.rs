use crate::{MANIFEST_FILE, Tool, wire};

use ata_types::json::serde_json::json;

#[test]
fn binding_refuses_declared_components_the_engine_cannot_run() {
    let prototype = include_str!("../../../../tools/textkit-pyo3/ata-tool.json");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(MANIFEST_FILE);
    for kind in ["generators", "verifiers"] {
        let mut manifest = wire::parse(prototype.as_bytes()).unwrap();
        manifest["components"][kind] = json!({"extra": {
            "version":"1", "command":["python3", "discover.py"], "files":["discover"]
        }});
        std::fs::write(&path, manifest.to_string()).unwrap();
        let Err(error) = Tool::load(path.clone(), "textkit-pyo3".into()) else {
            panic!("manifest with unsupported {kind} was accepted");
        };
        assert!(
            error
                .message
                .contains(&format!("components.{kind} are not supported")),
            "{}",
            error.message
        );
    }
}
