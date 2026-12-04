use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Component, Path, PathBuf},
    rc::Rc,
};

use ata_types::{
    idl::{Idl, Unit},
    json::parse_strict,
    protocol::{Check, RoleError, RoleIdentity, RunCase, SourceRole, TargetRole},
    trace::{Observation, Observed, Trace},
};
use serde_json::{Value as Json, json};

use crate::{Transport, failure, wire};

/// A negotiated plugin source role bound to a repository.
pub struct PluginSource {
    transport: Rc<RefCell<Transport>>,
    identity: RoleIdentity,
    root: String,
}

/// A negotiated plugin target role bound to a repository and output workspace.
pub struct PluginTarget {
    transport: Rc<RefCell<Transport>>,
    identity: RoleIdentity,
    root: String,
    out: String,
}

fn absolute_text(path: PathBuf) -> Result<String, RoleError> {
    if !path.is_absolute() {
        return Err(failure(format!(
            "plugin path must be absolute: {}",
            path.display()
        )));
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| failure("plugin paths must be UTF-8"))
}

fn revision(reply: Json) -> Result<String, String> {
    let mut reply = reply;
    wire::fields(&reply, &["revision"])?;
    take_string(&mut reply["revision"])
}

fn take_string(json: &mut Json) -> Result<String, String> {
    match json.take() {
        Json::String(s) => Ok(s),
        _ => Err("expected a string".into()),
    }
}

impl PluginSource {
    pub(crate) fn new(
        transport: Rc<RefCell<Transport>>,
        identity: RoleIdentity,
        root: PathBuf,
    ) -> Result<Self, RoleError> {
        Ok(Self {
            transport,
            identity,
            root: absolute_text(root)?,
        })
    }
}

impl SourceRole for PluginSource {
    fn identity(&self) -> RoleIdentity {
        self.identity.clone()
    }

    fn discover(&mut self) -> Result<Idl, RoleError> {
        self.transport.borrow_mut().call(
            "source.discover",
            json!({"role": self.identity.role, "root": self.root}),
            |reply| {
                let fields = wire::fields(&reply, &["idl"])?;
                Idl::from_json(&fields["idl"]).map_err(|err| err.to_string())
            },
        )
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        self.transport.borrow_mut().call(
            "source.revision",
            json!({"role": self.identity.role, "root": self.root, "unit": unit}),
            revision,
        )
    }

    fn record(&mut self, units: Vec<String>) -> Result<Vec<String>, RoleError> {
        let params = json!({"role": self.identity.role, "root": self.root, "units": units});
        self.transport
            .borrow_mut()
            .call("source.record", params, |mut reply| {
                wire::fields(&reply, &["traces"])?;
                let traces = reply["traces"]
                    .as_array_mut()
                    .ok_or("expected a traces array")?;
                if traces.len() != units.len() {
                    return Err("expected one trace per requested unit".into());
                }
                traces
                    .iter_mut()
                    .zip(units)
                    .map(|(trace, unit)| {
                        let text = take_string(trace)?;
                        let decoded: Trace = text
                            .parse()
                            .map_err(|err: ata_types::value::DecodeError| err.to_string())?;
                        if decoded.header.unit != unit {
                            return Err(format!(
                                "expected trace for {unit:?}, got {:?}",
                                decoded.header.unit
                            ));
                        }
                        Ok(text)
                    })
                    .collect()
            })
    }
}

impl PluginTarget {
    pub(crate) fn new(
        transport: Rc<RefCell<Transport>>,
        identity: RoleIdentity,
        root: PathBuf,
        out: PathBuf,
    ) -> Result<Self, RoleError> {
        Ok(Self {
            transport,
            identity,
            root: absolute_text(root)?,
            out: absolute_text(out)?,
        })
    }

    fn build_revision(&self, method: &str, unit: String) -> Result<String, RoleError> {
        self.transport.borrow_mut().call(
            method,
            json!({"role": self.identity.role, "root": self.root, "out": self.out, "unit": unit}),
            revision,
        )
    }
}

impl TargetRole for PluginTarget {
    fn identity(&self) -> RoleIdentity {
        self.identity.clone()
    }

    fn required_checks(&self) -> Vec<String> {
        self.identity.checks.clone()
    }

    fn scaffold(&mut self, unit: Unit) -> Result<Vec<String>, RoleError> {
        let unit = parse_strict(&unit.canonical).map_err(|err| failure(err.to_string()))?;
        self.transport.borrow_mut().call(
            "target.scaffold",
            json!({"role": self.identity.role, "root": self.root, "out": self.out, "unit": unit}),
            |reply| {
                let files = wire::strings(&wire::fields(&reply, &["files"])?["files"])?;
                if files.iter().any(|file| {
                    let mut parts = Path::new(file).components();
                    file.contains('\0')
                        || !matches!(parts.next(), Some(Component::Normal(_)))
                        || !parts.all(|p| matches!(p, Component::Normal(_)))
                }) {
                    return Err("scaffold paths must be relative to out".into());
                }
                Ok(files)
            },
        )
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        self.build_revision("target.revision", unit)
    }

    fn prepare(&mut self, unit: String) -> Result<String, RoleError> {
        self.build_revision("target.prepare", unit)
    }

    fn run(
        &mut self,
        unit: Unit,
        revision: String,
        observes: Vec<String>,
        cases: Vec<RunCase>,
    ) -> Result<Vec<Observed>, RoleError> {
        let unit = parse_strict(&unit.canonical).map_err(|err| failure(err.to_string()))?;
        let lengths: HashMap<_, _> = cases
            .iter()
            .map(|c| (c.case_id.as_str(), c.args.len()))
            .collect();
        let cases = cases
            .iter()
            .map(|case| {
                let mut input = json!({"case_id": case.case_id});
                input["args"] = Json::Array(
                    case.args
                        .iter()
                        .map(ata_types::value::Value::to_json)
                        .collect(),
                );
                input
            })
            .collect();
        let mut params = json!({"role": self.identity.role, "root": self.root, "out": self.out, "revision": revision, "observes": observes});
        params["unit"] = unit;
        params["cases"] = Json::Array(cases);
        self.transport
            .borrow_mut()
            .call("target.run", params, |mut reply| {
                wire::fields(&reply, &["revision", "observed"])?;
                if reply["revision"] != revision {
                    return Err("reply revision does not match requested revision".into());
                }
                let rows = reply["observed"]
                    .as_array_mut()
                    .ok_or("expected an observed array")?;
                rows.iter_mut()
                    .map(|row| {
                        let id = row
                            .as_object_mut()
                            .and_then(|object| object.remove("case_id"))
                            .ok_or("observation lacks case_id")?;
                        let id = match id {
                            Json::String(s) => s,
                            _ => return Err("case_id must be a string".into()),
                        };
                        let observation = Observation::from_json(row, &observes)
                            .map_err(|err| err.to_string())?;
                        let length = lengths
                            .get(id.as_str())
                            .zip(observation.after_args.as_ref());
                        if length.is_some_and(|(expected, after)| *expected != after.len()) {
                            return Err(format!(
                                "observation {id:?} after.args has the wrong length"
                            ));
                        }
                        Ok(Observed {
                            case_id: id,
                            observation,
                        })
                    })
                    .collect()
            })
    }

    fn check(&mut self, unit: String, revision: String) -> Result<Vec<Check>, RoleError> {
        self.transport.borrow_mut().call("target.check", json!({"role": self.identity.role, "root": self.root, "out": self.out, "unit": unit, "revision": revision}), |reply| {
            let fields = wire::fields(&reply, &["checks"])?;
            wire::array(&fields["checks"])?.iter().map(|check| {
                let fields = wire::object(check, &["id", "passed"], |key| key == "detail")?;
                Ok(Check {
                    id: wire::nonempty(&fields["id"])?.to_owned(),
                    passed: fields["passed"].as_bool().ok_or("check passed must be a boolean")?,
                    detail: fields.get("detail").map(wire::string).transpose()?.map(str::to_owned),
                })
            }).collect()
        })
    }
}
