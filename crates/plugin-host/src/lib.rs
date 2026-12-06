//! Plugin process lifecycle and JSON-RPC transport to source/target roles.

mod manifest;
mod roles;
mod transport;
mod wire;

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use ata_types::protocol::{RoleError, is_selector};
use serde_json::json;

pub use manifest::Manifest;
pub use roles::{PluginSource, PluginTarget};
use transport::Transport;

const PROTOCOL: &str = "ata-plugin/0";
const TIMEOUT: Duration = Duration::from_secs(300);

/// A negotiated plugin process. Bound roles keep the session alive; the last handle shuts it down.
pub struct Plugin {
    manifest: Manifest,
    transport: Rc<RefCell<Transport>>,
    units: roles::Units,
}

impl Plugin {
    /// Discover an installed plugin and negotiate a session.
    pub fn load(name: String) -> Result<Self, RoleError> {
        let (manifest, directory) = Manifest::discover(name)?;
        Self::spawn(manifest, directory)
    }

    /// Validate both selectors before discovery and negotiate only if the manifest declares the role.
    pub fn load_role(name: String, role: String) -> Result<Self, RoleError> {
        if !is_selector(&role) {
            return Err(failure("role id must be one path component"));
        }
        let (manifest, directory) = Manifest::discover(name)?;
        if !manifest.roles.iter().any(|entry| entry.id == role) {
            return Err(failure(format!("no role {role:?} in the plugin manifest")));
        }
        Self::spawn(manifest, directory)
    }

    /// Spawn a plugin with the protocol's default timeout per call.
    pub fn spawn(manifest: Manifest, directory: PathBuf) -> Result<Self, RoleError> {
        Self::spawn_with_timeout(manifest, directory, TIMEOUT)
    }

    /// Spawn and negotiate a plugin, allowing at most `timeout` for each exchange.
    pub fn spawn_with_timeout(
        manifest: Manifest,
        directory: PathBuf,
        timeout: Duration,
    ) -> Result<Self, RoleError> {
        let mut transport = Transport::spawn(&manifest, &directory, timeout)?;
        transport.call("initialize", json!({"protocols":[PROTOCOL]}), |reply| {
            let fields = wire::fields(&reply, &["protocol", "name", "version", "roles"])?;
            if fields["protocol"] != PROTOCOL {
                return Err("plugin did not select an offered protocol".into());
            }
            let roles = manifest::roles(&fields["roles"])?;
            if fields["name"] != manifest.name
                || fields["version"] != manifest.version
                || roles.len() != manifest.roles.len()
                || !roles.iter().all(|role| manifest.roles.contains(role))
            {
                return Err("plugin identity or roles differ from the manifest".into());
            }
            Ok(())
        })?;
        transport.initialized();
        Ok(Self {
            manifest,
            transport: Rc::new(RefCell::new(transport)),
            units: Rc::default(),
        })
    }

    /// Bind a declared source role to an absolute repository path.
    pub fn source(&self, role: String, root: PathBuf) -> Result<PluginSource, RoleError> {
        let entry = self
            .manifest
            .roles
            .iter()
            .find(|r| r.id == role && r.kind == manifest::Kind::Source)
            .ok_or_else(|| failure(format!("no source role {role:?} in the plugin manifest")))?;
        PluginSource::new(
            self.transport.clone(),
            self.manifest.identity(entry),
            entry.lang.clone(),
            root,
            self.units.clone(),
        )
    }

    /// Bind a declared target role to absolute repository and output paths.
    pub fn target(
        &self,
        role: String,
        root: PathBuf,
        out: PathBuf,
    ) -> Result<PluginTarget, RoleError> {
        let entry = self
            .manifest
            .roles
            .iter()
            .find(|r| r.id == role && matches!(r.kind, manifest::Kind::Target { .. }))
            .ok_or_else(|| failure(format!("no target role {role:?} in the plugin manifest")))?;
        let source = self
            .manifest
            .roles
            .iter()
            .find(|r| r.kind == manifest::Kind::Source)
            .map(|r| r.id.clone());
        PluginTarget::new(
            self.transport.clone(),
            self.manifest.identity(entry),
            root,
            out,
            self.units.clone(),
            source,
        )
    }
}

fn failure(message: impl Into<String>) -> RoleError {
    RoleError {
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_selectors_fail_before_discovery() {
        let err = Plugin::load_role(
            "no-such-plugin-for-invalid-selector-test".into(),
            "../role".into(),
        )
        .err()
        .unwrap();
        assert_eq!(err.message, "role id must be one path component");
        let err = Plugin::load("../plugin".into()).err().unwrap();
        assert_eq!(err.message, "plugin name must be one path component");
    }
}
