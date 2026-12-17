//! Installed-tool search across tool roots.

use std::fs;

use ata_host::MANIFEST_FILE;
use ata_runtime::{InitOptions, Runtime, RuntimeConfig, ToolSource};

use crate::fixture::*;

#[test]
fn installed_tool_search_preserves_root_and_named_directory_order() {
    let fixture = Fixture::new();
    fixture.install_tool(false);
    let earlier = fixture._temp.path().join("earlier");
    let named = earlier.join(TOOL);
    fs::create_dir_all(&named).unwrap();
    fs::write(named.join(MANIFEST_FILE), "{}").unwrap();
    let direct_tool = fixture.tools.join(TOOL);
    fs::copy(direct_tool.join(MANIFEST_FILE), earlier.join(MANIFEST_FILE)).unwrap();
    let options = InitOptions {
        tool: ToolSource::Installed(TOOL.into()),
        source: None,
        target: None,
        workspace: "migrated".into(),
        snapshot: false,
    };
    for roots in [
        vec![earlier, direct_tool.clone()],
        vec![named, direct_tool.clone()],
    ] {
        let Err(err) = Runtime::init(
            fixture.root.clone(),
            options.clone(),
            RuntimeConfig {
                tool_roots: roots,
                allow_direct: true,
                key_dir: Some(fixture.key.clone()),
                authority_dir: None,
                separate: false,
            },
        ) else {
            panic!("a later tool overrode the first named manifest");
        };
        assert!(err.message.contains("missing"), "{}", err.message);
    }
    assert!(
        Runtime::init(
            fixture.root.clone(),
            options.clone(),
            RuntimeConfig {
                tool_roots: vec![direct_tool.clone()],
                allow_direct: false,
                key_dir: Some(fixture.key.clone()),
                authority_dir: None,
                separate: false,
            },
        )
        .is_err()
    );
    assert!(
        Runtime::init(
            fixture.root.clone(),
            options,
            RuntimeConfig {
                tool_roots: vec![direct_tool],
                allow_direct: true,
                key_dir: Some(fixture.key.clone()),
                authority_dir: None,
                separate: false,
            },
        )
        .is_ok()
    );
}
