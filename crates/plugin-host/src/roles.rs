//! Stage-1 plugin roles behind the point-keyed role interface.
//!
//! Temporary adapter (listed in the P4 report): a Stage-1 trace case becomes a one-step,
//! one-point scenario (`call` with the positional argument list as input, point
//! `after-call` with `result` plus the trace's observations), and the scenario id serves
//! as the Stage-1 case id on replay. The IDL a Stage-1 plugin needs for `scaffold` and
//! `run` stays inside this crate; the kernel receives only unit ids.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::{Component, Path, PathBuf},
    rc::Rc,
};

use ata_types::{
    idl::Idl,
    protocol::{Check, Recording, RoleError, RoleIdentity, SourceRole, TargetRole},
    scenario::{ExecutionReply, Observation, Outcome, PointObservation, Scenario},
    trace::{self, Trace},
    value::{Data, Value},
};
use serde_json::{Value as Json, json};

use crate::{Transport, failure, wire};

/// Canonical IDL units by id, shared by the roles of one plugin process.
pub(crate) type Units = Rc<RefCell<BTreeMap<String, Json>>>;

const POINT: &str = "after-call";

/// A negotiated plugin source role bound to a repository.
pub struct PluginSource {
    transport: Rc<RefCell<Transport>>,
    identity: RoleIdentity,
    lang: String,
    root: String,
    units: Units,
}

/// A negotiated plugin target role bound to a repository and output workspace.
pub struct PluginTarget {
    transport: Rc<RefCell<Transport>>,
    identity: RoleIdentity,
    root: String,
    out: String,
    units: Units,
    source: Option<String>,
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
        lang: String,
        root: PathBuf,
        units: Units,
    ) -> Result<Self, RoleError> {
        Ok(Self {
            transport,
            identity,
            lang,
            root: absolute_text(root)?,
            units,
        })
    }
}

impl SourceRole for PluginSource {
    fn identity(&self) -> RoleIdentity {
        self.identity.clone()
    }

    fn discover(&mut self) -> Result<Vec<String>, RoleError> {
        let idl = discover(
            &self.transport,
            &self.identity.role,
            &self.root,
            &self.units,
        )?;
        Ok(idl.units.into_iter().map(|unit| unit.id).collect())
    }

    fn revision(&mut self, unit: String) -> Result<String, RoleError> {
        self.transport.borrow_mut().call(
            "source.revision",
            json!({"role": self.identity.role, "root": self.root, "unit": unit}),
            revision,
        )
    }

    fn record(&mut self, units: Vec<String>) -> Result<Vec<Recording>, RoleError> {
        // The Stage-1 invariants the kernel used to check now live here: each case's arity
        // must match the discovered IDL unit and the trace language the source role's.
        if units
            .iter()
            .any(|unit| !self.units.borrow().contains_key(unit))
        {
            discover(
                &self.transport,
                &self.identity.role,
                &self.root,
                &self.units,
            )?;
        }
        let arity: HashMap<String, usize> = units
            .iter()
            .map(|unit| {
                let params = self
                    .units
                    .borrow()
                    .get(unit)
                    .and_then(|u| u["params"].as_array().map(Vec::len));
                params
                    .map(|n| (unit.clone(), n))
                    .ok_or_else(|| failure(format!("unit {unit:?} is not in the plugin's IDL")))
            })
            .collect::<Result<_, _>>()?;
        let lang = self.lang.clone();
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
                        if decoded.header.lang != lang {
                            return Err("trace language disagrees with the source role".into());
                        }
                        if decoded
                            .cases
                            .iter()
                            .any(|case| case.args.len() != arity[&unit])
                        {
                            return Err(format!(
                                "trace case arity does not match the IDL for {unit:?}"
                            ));
                        }
                        recording(decoded)
                    })
                    .collect()
            })
    }
}

fn discover(
    transport: &Rc<RefCell<Transport>>,
    role: &str,
    root: &str,
    units: &Units,
) -> Result<Idl, RoleError> {
    let idl = transport.borrow_mut().call(
        "source.discover",
        json!({"role": role, "root": root}),
        |reply| {
            let fields = wire::fields(&reply, &["idl"])?;
            Idl::from_json(&fields["idl"]).map_err(|err| err.to_string())
        },
    )?;
    let mut cache = units.borrow_mut();
    for unit in &idl.units {
        let json = serde_json::from_str(&unit.canonical).map_err(|err| failure(err.to_string()))?;
        cache.insert(unit.id.clone(), json);
    }
    Ok(idl)
}

/// The argument list of a scenario in the exact one-call representation this adapter
/// produces, or `None` for anything else (more steps, other actions or points).
fn legacy_call(scenario: &Scenario) -> Option<&Json> {
    let body = scenario.body.as_object()?;
    let [step] = body.get("steps")?.as_array()?.as_slice() else {
        return None;
    };
    let points = body.get("points")?.as_object()?;
    let decl = points.get(POINT).filter(|_| points.len() == 1)?;
    let components = decl["components"].as_array()?;
    let input = step.get("input")?;
    (step.as_object()?.len() == 2
        && step["action"] == "call"
        && input.is_array()
        && body.len() == 2
        && decl["after_step"] == 0
        && components.first().is_some_and(|c| c == "result"))
    .then_some(input)
}

fn list(values: Vec<Value>) -> Value {
    Value {
        data: Data::List(values),
        native: None,
    }
}

/// Map each Stage-1 case to a one-point scenario and its observation.
fn recording(trace: Trace) -> Result<Recording, String> {
    let mut components = vec!["result".to_owned()];
    components.extend(trace.header.observes.iter().cloned());
    let points = json!({POINT: {"after_step": 0, "components": components}});
    let mut scenarios = Vec::with_capacity(trace.cases.len());
    let mut reply = ExecutionReply::default();
    for case in trace.cases {
        let body = json!({"steps": [{"action": "call", "input": list(case.args).to_json()}], "points": points});
        let scenario = Scenario::from_body(body).map_err(|err| err.to_string())?;
        reply.observations.push(PointObservation {
            scenario_id: scenario.scenario_id.clone(),
            point: POINT.into(),
            observation: observation(case.observation),
        });
        scenarios.push(scenario);
    }
    Ok(Recording {
        unit: trace.header.unit,
        revision: trace.header.revision,
        scenarios,
        reply,
    })
}

fn observation(observed: trace::Observation) -> Observation {
    let mut observation = Observation {
        result: Some(match observed.result {
            trace::Outcome::Ok(value) => Outcome::Ok(value),
            trace::Outcome::Error(info) => Outcome::Error(ata_types::scenario::ErrorInfo {
                kind: info.kind,
                message: info.message,
                native: info.native,
            }),
        }),
        values: BTreeMap::new(),
    };
    if let Some(after) = observed.after_args {
        observation.values.insert("args_after".into(), list(after));
    }
    observation.values.extend(observed.channels);
    observation
}

impl PluginTarget {
    pub(crate) fn new(
        transport: Rc<RefCell<Transport>>,
        identity: RoleIdentity,
        root: PathBuf,
        out: PathBuf,
        units: Units,
        source: Option<String>,
    ) -> Result<Self, RoleError> {
        Ok(Self {
            transport,
            identity,
            root: absolute_text(root)?,
            out: absolute_text(out)?,
            units,
            source,
        })
    }

    /// The Stage-1 IDL unit a plugin target expects, from this plugin's source role.
    fn unit(&self, unit: &str) -> Result<Json, RoleError> {
        if let Some(json) = self.units.borrow().get(unit) {
            return Ok(json.clone());
        }
        let source = self.source.as_deref().ok_or_else(|| {
            failure("a Stage-1 target needs the IDL from its own plugin's source role")
        })?;
        discover(&self.transport, source, &self.root, &self.units)?;
        self.units
            .borrow()
            .get(unit)
            .cloned()
            .ok_or_else(|| failure(format!("unit {unit:?} is not in the plugin's IDL")))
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

    fn scaffold(&mut self, unit: String) -> Result<Vec<String>, RoleError> {
        let unit = self.unit(&unit)?;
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
        unit: String,
        revision: String,
        scenarios: Vec<Scenario>,
    ) -> Result<ExecutionReply, RoleError> {
        let unit = self.unit(&unit)?;
        let mut observes: Vec<String> = Vec::new();
        let mut lengths = HashMap::new();
        let mut cases = Vec::with_capacity(scenarios.len());
        for scenario in &scenarios {
            for point in scenario.points() {
                for component in point.components {
                    if component != "result" && !observes.contains(&component) {
                        observes.push(component);
                    }
                }
            }
            let args = legacy_call(scenario).ok_or_else(|| {
                failure(format!(
                    "scenario {} is not a single Stage-1 call (one `call` step with a positional argument list and one after-call point after it); a Stage-1 target cannot run it",
                    scenario.scenario_id
                ))
            })?;
            let count = args.as_array().expect("checked list").len();
            lengths.insert(scenario.scenario_id.clone(), count);
            cases.push(json!({"case_id": scenario.scenario_id, "args": args}));
        }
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
                let observations = rows
                    .iter_mut()
                    .map(|row| {
                        let id = row
                            .as_object_mut()
                            .and_then(|object| object.remove("case_id"))
                            .ok_or("observation lacks case_id")?;
                        let id = match id {
                            Json::String(s) => s,
                            _ => return Err("case_id must be a string".into()),
                        };
                        let observed = trace::Observation::from_json(row, &observes)
                            .map_err(|err| err.to_string())?;
                        let length = lengths.get(id.as_str()).zip(observed.after_args.as_ref());
                        if length.is_some_and(|(expected, after)| *expected != after.len()) {
                            return Err(format!(
                                "observation {id:?} after.args has the wrong length"
                            ));
                        }
                        Ok(PointObservation {
                            scenario_id: id,
                            point: POINT.into(),
                            observation: observation(observed),
                        })
                    })
                    .collect::<Result<_, String>>()?;
                Ok(ExecutionReply {
                    observations,
                    failures: Vec::new(),
                })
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
