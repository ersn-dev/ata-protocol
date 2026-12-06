use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    str::FromStr,
};

use ata_types::{
    json::parse_strict,
    protocol::{RoleError, RoleIdentity, is_selector},
    trace::is_observation_name,
};
use serde_json::Value as Json;

use crate::{failure, wire};

const FILE: &str = "ata-plugin.json";
const SCHEMA: &str = "urn:ata-protocol:schema:plugin:0";

/// An installed plugin's command and declared roles (ADR-018).
#[derive(Debug, Clone)]
pub struct Manifest {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) command: Vec<String>,
    pub(crate) roles: Vec<Role>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Role {
    pub(crate) id: String,
    /// Compared with the plugin's `initialize` reply and with recorded trace headers inside the
    /// Stage-1 adapter; never passed to the kernel.
    pub(crate) lang: String,
    pub(crate) kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    Source,
    Target {
        checks: Vec<String>,
        observes: Vec<String>,
    },
}

fn extension(name: &str) -> bool {
    let Some(name) = name.strip_prefix("x-") else {
        return false;
    };
    let mut bytes = name.bytes();
    let initial = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    bytes.next().is_some_and(initial) && bytes.all(|b| initial(b) || b"._/-".contains(&b))
}

impl FromStr for Manifest {
    type Err = RoleError;

    fn from_str(text: &str) -> Result<Self, RoleError> {
        let json = parse_strict(text).map_err(|err| failure(err.to_string()))?;
        Self::from_json(&json).map_err(failure)
    }
}

impl Manifest {
    fn from_json(json: &Json) -> Result<Self, String> {
        let object = wire::object(
            json,
            &["schema", "name", "version", "command", "roles"],
            extension,
        )?;
        if object["schema"] != SCHEMA {
            return Err("unsupported plugin manifest schema".into());
        }
        let name = wire::string(&object["name"])?;
        if !is_selector(name) {
            return Err("plugin name must be one path component".into());
        }
        let command = wire::strings(&object["command"])?;
        if command.first().is_none_or(String::is_empty)
            || command.iter().any(|arg| arg.contains('\0'))
        {
            return Err("invalid plugin command argv".into());
        }
        Ok(Self {
            name: name.to_owned(),
            version: wire::nonempty(&object["version"])?.to_owned(),
            command,
            roles: roles(&object["roles"])?,
        })
    }

    pub(crate) fn identity(&self, role: &Role) -> RoleIdentity {
        let (checks, observes) = match &role.kind {
            Kind::Source => (Vec::new(), Vec::new()),
            Kind::Target { checks, observes } => (checks.clone(), observes.clone()),
        };
        RoleIdentity {
            plugin: self.name.clone(),
            version: self.version.clone(),
            role: role.id.clone(),
            checks,
            observes,
        }
    }

    /// Find and read a named manifest from the configured user plugin directories.
    /// Returns the parsed manifest and the absolute directory that contains it.
    pub fn discover(name: String) -> Result<(Self, PathBuf), RoleError> {
        if !is_selector(&name) {
            return Err(failure("plugin name must be one path component"));
        }
        if let Some(paths) = env::var_os("ATA_PLUGIN_PATH") {
            discover_in(
                &name,
                env::split_paths(&paths).filter(|p| !p.as_os_str().is_empty()),
                true,
            )
        } else {
            let config = env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| {
                    env::var_os("HOME")
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                        .map(|p| p.join(".config"))
                })
                .ok_or_else(|| failure("no absolute user plugin configuration directory"))?;
            discover_in(&name, [config.join("ata/plugins")], false)
        }
    }
}

fn discover_in(
    name: &str,
    roots: impl IntoIterator<Item = PathBuf>,
    allow_direct: bool,
) -> Result<(Manifest, PathBuf), RoleError> {
    for root in roots {
        if let Some(found) = read_manifest(name, &root.join(name), false)? {
            return Ok(found);
        }
        if let Some(found) = allow_direct
            .then(|| read_manifest(name, &root, true))
            .transpose()?
            .flatten()
        {
            return Ok(found);
        }
    }
    Err(failure(format!("plugin {name:?} is not installed")))
}

fn read_manifest(
    name: &str,
    directory: &Path,
    allow_other: bool,
) -> Result<Option<(Manifest, PathBuf)>, RoleError> {
    let file = directory.join(FILE);
    match fs::read_to_string(&file) {
        Ok(text) => {
            let manifest: Manifest = text.parse().map_err(|err: RoleError| {
                failure(format!("{}: {}", file.display(), err.message))
            })?;
            if manifest.name != name {
                return if allow_other {
                    Ok(None)
                } else {
                    Err(failure(format!(
                        "{}: expected plugin {name:?}, got {:?}",
                        file.display(),
                        manifest.name
                    )))
                };
            }
            let directory = std::path::absolute(directory)
                .map_err(|err| failure(format!("{}: {err}", directory.display())))?;
            Ok(Some((manifest, directory)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(failure(format!("{}: {err}", file.display()))),
    }
}

pub(crate) fn roles(json: &Json) -> Result<Vec<Role>, String> {
    let mut ids = HashSet::new();
    let roles = wire::array(json)?;
    if roles.is_empty() {
        return Err("plugin must declare at least one role".into());
    }
    roles
        .iter()
        .map(|role| {
            let kind = match role["role"].as_str() {
                Some("source") => {
                    wire::object(role, &["id", "role", "lang"], extension)?;
                    Kind::Source
                }
                Some("target") => {
                    wire::object(
                        role,
                        &["id", "role", "lang", "checks", "observes"],
                        extension,
                    )?;
                    let mut checks = wire::strings(&role["checks"])?;
                    checks.sort_unstable();
                    if checks.first().is_some_and(String::is_empty)
                        || checks.windows(2).any(|w| w[0] == w[1])
                    {
                        return Err("target check ids must be nonempty and unique".into());
                    }
                    let mut observes = wire::strings(&role["observes"])?;
                    observes.sort_unstable();
                    if observes.iter().any(|name| !is_observation_name(name))
                        || observes.windows(2).any(|w| w[0] == w[1])
                    {
                        return Err("target observation names must be valid and unique".into());
                    }
                    Kind::Target { checks, observes }
                }
                _ => return Err("role must be source or target".into()),
            };
            let id = wire::string(&role["id"])?;
            if !is_selector(id) {
                return Err("role id must be one path component".into());
            }
            if !ids.insert(id) {
                return Err(format!("duplicate role id {id:?}"));
            }
            Ok(Role {
                id: id.to_owned(),
                lang: wire::nonempty(&role["lang"])?.to_owned(),
                kind,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_uses_configured_roots_and_rejects_mismatched_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let wrong = root.join("wrong");
        fs::create_dir(&wrong).unwrap();
        let manifest = include_str!("../../fake-plugin/plugin/ata-plugin.json");
        fs::write(wrong.join(FILE), manifest).unwrap();
        assert!(discover_in("wrong", [root.to_owned()], false).is_err());
        assert!(discover_in("fake", [wrong.clone()], false).is_err());
        let (found, directory) = discover_in("fake", [wrong.clone()], true).unwrap();
        assert_eq!(found.name, "fake");
        assert_eq!(directory, wrong);
    }
}
