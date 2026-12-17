//! The `default` operations (tool protocol §3.3), which the host ships as the host commands
//! `ata operation discover` and `ata operation prepare`. Each answers one operation request
//! with its reply envelope; a refusal is an `error` reply, never a nonzero exit.

use std::{
    env, io,
    path::Path,
    process::{Command, Stdio},
};

use ata_types::json::serde_json::{Map, Value as Json, json};

use crate::{MANIFEST_FILE, command, json};

struct Refusal {
    code: &'static str,
    message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

fn envelope(result: Result<Json, Refusal>) -> Json {
    match result {
        Ok(ok) => json!({ "ok": ok }),
        Err(Refusal { code, message }) => json!({"error": {"code": code, "message": message}}),
    }
}

/// Default `discover`: the units are the keys of the `scenario_pools` map of the manifest in
/// `directory` (the manifest directory, where the host runs operations).
pub fn discover(request: &[u8], directory: &Path) -> Json {
    envelope(read_request(request, "discover").and_then(|_| {
        let path = directory.join(MANIFEST_FILE);
        let manifest = json::read(&path)
            .and_then(|bytes| json::parse(&bytes))
            .map_err(|err| refuse("invalid_manifest", err))?;
        let pools = manifest
            .get("scenario_pools")
            .and_then(Json::as_object)
            .ok_or_else(|| {
                refuse(
                    "invalid_manifest",
                    format!("{} has no scenario_pools map", path.display()),
                )
            })?;
        let sources = manifest.get("sources").and_then(Json::as_object);
        let single_source = sources
            .filter(|s| s.len() == 1)
            .and_then(|s| s.keys().next())
            .map(String::as_str);
        let multi_source = sources.is_some_and(|s| s.len() > 1);
        let emit_objects = multi_source || pools.values().any(Json::is_object);
        let units = if emit_objects {
            let mut list = Vec::with_capacity(pools.len());
            for (unit, entry) in pools {
                let source = if let Some(obj) = entry.as_object() {
                    obj.get("source")
                        .and_then(Json::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            refuse(
                                "invalid_manifest",
                                format!("scenario_pools[{unit:?}] is missing source"),
                            )
                        })?
                } else if let Some(single) = single_source {
                    single
                } else {
                    return Err(refuse(
                        "invalid_manifest",
                        format!(
                            "scenario_pools[{unit:?}] must specify source when multiple sources are declared"
                        ),
                    ));
                };
                list.push(json!({"id": unit, "source": source}));
            }
            Json::Array(list)
        } else {
            json!(pools.keys().collect::<Vec<_>>())
        };
        Ok(json!({"units": units}))
    }))
}

/// Default `prepare`: run the optional `slots.build` argument vector in the session workspace,
/// then return `slots.artifacts` (none by default) and `slots.target_artifact` for the host to
/// validate and bind.
pub fn prepare(request: &[u8]) -> Json {
    envelope(read_request(request, "prepare").and_then(|request| {
        let workspace = request["session"]["workspace"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| {
                refuse(
                    "invalid_request",
                    "session.workspace must be an absolute path",
                )
            })?;
        let empty = Map::new();
        let slots = match request.get("slots") {
            None => &empty,
            Some(slots) => json::fields(
                slots,
                &[],
                &["build", "artifacts", "target_artifact", "env"],
                true,
            )
            .map_err(|err| refuse("invalid_slots", format!("prepare slots: {err}")))?,
        };
        let env = match slots.get("env") {
            None => Vec::new(),
            Some(env) => parse_env(env)?,
        };
        if let Some(build) = slots.get("build") {
            run_build(build, &env, workspace)?;
        }
        let mut ok =
            json!({"artifacts": slots.get("artifacts").cloned().unwrap_or_else(|| json!({}))});
        if let Some(target) = slots.get("target_artifact") {
            ok["target_artifact"] = target.clone();
        }
        Ok(ok)
    }))
}

fn read_request(request: &[u8], operation: &str) -> Result<Json, Refusal> {
    let request = json::parse(request).map_err(|err| refuse("invalid_request", err))?;
    if request["operation"] != operation {
        return Err(refuse(
            "invalid_request",
            format!("expected a {operation} request"),
        ));
    }
    Ok(request)
}

fn parse_env(env: &Json) -> Result<Vec<(&str, &str)>, Refusal> {
    let invalid = || {
        refuse(
            "invalid_slots",
            "prepare slots.env must be an object of string variables",
        )
    };
    let map = env.as_object().ok_or_else(invalid)?;
    let mut pairs = Vec::with_capacity(map.len());
    for (key, value) in map {
        if key.is_empty() || key.contains(['=', '\0']) {
            return Err(refuse(
                "invalid_slots",
                format!("prepare slots.env has invalid variable name {key:?}"),
            ));
        }
        let value = value
            .as_str()
            .filter(|v| !v.contains('\0'))
            .ok_or_else(invalid)?;
        pairs.push((key.as_str(), value));
    }
    Ok(pairs)
}

/// Run the build step directly, without a shell: a bare executable name searched on the
/// absolute `PATH` entries (tool protocol §2.4), arguments verbatim, the workspace as working
/// directory. Its stdout joins stderr so the reply stays the only stdout output.
fn run_build(build: &Json, env: &[(&str, &str)], workspace: &Path) -> Result<(), Refusal> {
    let invalid = || {
        refuse(
            "invalid_slots",
            "prepare slots.build must be a nonempty array of strings",
        )
    };
    let argv = build
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|arg| {
            arg.as_str()
                .filter(|arg| !arg.contains('\0'))
                .ok_or_else(invalid)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (name, arguments) = argv.split_first().ok_or_else(invalid)?;
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(refuse(
            "invalid_slots",
            format!("build executable {name:?} must be a bare command name"),
        ));
    }
    let program = command::search_path(name, &env::var_os("PATH").unwrap_or_default())
        .map_err(|err| refuse("build_failed", err))?;
    let status = Command::new(program)
        .args(arguments)
        .current_dir(workspace)
        .env_remove("ATA_AUTHORITY_DIR")
        .env_remove("XDG_DATA_HOME")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::from(io::stderr()))
        .status()
        .map_err(|err| refuse("build_failed", format!("build command {name:?}: {err}")))?;
    if !status.success() {
        return Err(refuse(
            "build_failed",
            format!("build command {name:?} exited with {status}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
