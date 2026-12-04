//! ATA's stage-1 test language, served over the plugin protocol.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufRead, Write},
    path::Path,
};

use ata_types::{
    idl::{self, Idl, Type, TypeKind, Unit},
    json::{canonical_json, digest, parse_strict, serde_json},
    trace::{self, Observation, Trace, is_observation_name},
    value::Value,
};
use serde_json::{Map, Value as Json, json};

const MANIFEST: &str = include_str!("../plugin/ata-plugin.json");
const PROTOCOL: &str = "ata-plugin/0";

struct RpcError(i64, String);

type RpcResult = Result<Json, RpcError>;

fn bad(message: impl ToString) -> RpcError {
    RpcError(-32602, message.to_string())
}

fn failed(message: impl ToString) -> RpcError {
    RpcError(1, message.to_string())
}

fn fields<'a>(value: &'a Json, names: &[&str]) -> Result<&'a Map<String, Json>, &'static str> {
    let object = value.as_object().ok_or("expected an object")?;
    if object.len() != names.len() || names.iter().any(|key| !object.contains_key(*key)) {
        return Err("incorrect object members");
    }
    Ok(object)
}

fn string(value: &Json) -> Result<&str, &'static str> {
    value.as_str().ok_or("expected a string")
}

fn array(value: &Json) -> Result<&[Json], &'static str> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or("expected an array")
}

fn absolute(value: &Json) -> Result<&Path, RpcError> {
    let path = Path::new(string(value).map_err(bad)?);
    if !path.is_absolute() {
        return Err(bad("expected an absolute path"));
    }
    Ok(path)
}

fn read(path: &Path) -> Result<Vec<u8>, RpcError> {
    fs::read(path).map_err(|err| failed(format!("{}: {err}", path.display())))
}

fn parse_bytes(bytes: &[u8]) -> Result<Json, RpcError> {
    parse_strict(std::str::from_utf8(bytes).map_err(failed)?).map_err(failed)
}

fn program(root: &Path) -> Result<Json, RpcError> {
    let program = parse_bytes(&read(&root.join("fake/units.json"))?)?;
    fields(&program, &["units"]).map_err(failed)?;
    array(&program["units"]).map_err(failed)?;
    Ok(program)
}

fn entry<'a>(program: &'a Json, unit: &str) -> Result<&'a Json, RpcError> {
    let mut matching = array(&program["units"])
        .map_err(failed)?
        .iter()
        .filter(|entry| entry["id"] == unit);
    let first = matching
        .next()
        .ok_or_else(|| failed(format!("unknown fake unit {unit:?}")))?;
    if matching.next().is_some() {
        return Err(failed(format!("duplicate fake unit {unit:?}")));
    }
    Ok(first)
}

fn source_revision(entry: &Json) -> Result<String, RpcError> {
    canonical_json(entry).map(digest).map_err(failed)
}

fn discover(root: &Path) -> RpcResult {
    let mut program = program(root)?;
    let units = program["units"]
        .as_array_mut()
        .expect("units array checked");
    let units: Vec<_> = units.iter_mut().map(|entry| {
        json!({"id":entry["id"].take(), "kind":"function", "params":entry["params"].take(), "returns":entry["returns"].take()})
    }).collect();
    let idl = Idl::from_json(&json!({"schema":idl::SCHEMA, "units":units})).map_err(failed)?;
    Ok(json!({"idl":parse_strict(&idl.to_canonical()).map_err(failed)?}))
}

fn record(root: &Path, units: &[Json]) -> RpcResult {
    let ids = units
        .iter()
        .map(string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(bad)?;
    if ids.is_empty() {
        return Ok(json!({"traces": []}));
    }
    let program = program(root)?;
    let mut traces = Vec::with_capacity(ids.len());
    for id in ids {
        let entry = entry(&program, id)?;
        let observes = entry
            .get("observes")
            .map(array)
            .transpose()
            .map_err(failed)?
            .unwrap_or_default();
        let header = json!({"schema":trace::SCHEMA, "unit":id,
            "source":{"lang":"fake", "revision":source_revision(entry)?},
            "compare":{"key_order":false,"messages":false}, "observes":observes});
        let mut text = header.to_string();
        text.push('\n');
        for case in array(&entry["cases"]).map_err(failed)? {
            text.push_str(&case.to_string());
            text.push('\n');
        }
        let trace: Trace = text.parse().map_err(failed)?;
        traces.push(trace.to_canonical());
    }
    Ok(json!({"traces":traces}))
}

fn filename(unit: &str) -> String {
    let hash = digest(unit);
    format!("{}.json", &hash["sha256:".len().."sha256:".len() + 32])
}

fn require_supported_types(unit: &Unit) -> Result<(), RpcError> {
    let mut types: Vec<&Type> = unit.params.iter().map(|param| &param.ty).collect();
    types.push(&unit.returns);
    while let Some(ty) = types.pop() {
        match &ty.kind {
            TypeKind::Unknown => return Err(unsupported_type("unknown")),
            TypeKind::Extension { name, .. } => return Err(unsupported_type(name)),
            TypeKind::List { items, .. } => types.push(items),
            TypeKind::Map { key, value } => types.extend([key.as_ref(), value.as_ref()]),
            _ => {}
        }
    }
    Ok(())
}

fn unsupported_type(name: &str) -> RpcError {
    failed(format!(
        "unsupported_interface: fake target cannot represent IDL type {name:?}"
    ))
}

fn scaffold(out: &Path, unit: &Unit) -> RpcResult {
    require_supported_types(unit)?;
    let name = filename(&unit.id);
    let path = out.join(&name);
    fs::create_dir_all(out).map_err(failed)?;
    match fs::File::create_new(&path) {
        Ok(mut file) => {
            serde_json::to_writer(&mut file, &json!({"unit":unit.id, "table":[]}))
                .map_err(failed)?;
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && path.is_file() => {}
        Err(err) => return Err(failed(format!("{}: {err}", path.display()))),
    }
    Ok(json!({"files":[name]}))
}

fn inputs(value: &Json) -> Result<Vec<Value>, String> {
    array(value)?
        .iter()
        .map(|value| Value::from_json(value).map_err(|err| err.to_string()))
        .collect()
}

fn args_key(args: &[Value]) -> String {
    let mut key = String::from("[");
    for (index, value) in args.iter().enumerate() {
        if index != 0 {
            key.push(',');
        }
        key.push_str(&value.to_canonical());
    }
    key.push(']');
    key
}

fn table(bytes: &[u8], unit: &str) -> Result<HashMap<String, Observation>, RpcError> {
    let doc = parse_bytes(bytes)?;
    fields(&doc, &["unit", "table"]).map_err(failed)?;
    if doc["unit"] != unit {
        return Err(failed("table unit does not match requested unit"));
    }
    let mut table = HashMap::new();
    for row in array(&doc["table"]).map_err(failed)? {
        fields(row, &["args", "observation"]).map_err(failed)?;
        let args = inputs(&row["args"]).map_err(failed)?;
        let value = &row["observation"];
        let mut observes = Vec::new();
        if value.get("after").is_some() {
            observes.push("args_after".to_owned());
        }
        if value.get("channels").is_some() {
            observes.push("stdout".to_owned());
        }
        let observation = Observation::from_json(value, &observes).map_err(failed)?;
        if observation
            .after_args
            .as_ref()
            .is_some_and(|after| after.len() != args.len())
        {
            return Err(failed("after.args length differs from args"));
        }
        table.entry(args_key(&args)).or_insert(observation);
    }
    Ok(table)
}

fn read_revision(out: &Path, unit: &str, revision: &str) -> Result<Vec<u8>, RpcError> {
    let bytes = read(&out.join(filename(unit)))?;
    if digest(&bytes) != revision {
        return Err(failed("stale target revision"));
    }
    Ok(bytes)
}

fn run(out: &Path, unit: &Unit, revision: &str, observes: &[Json], cases: &[Json]) -> RpcResult {
    require_supported_types(unit)?;
    let mut names = HashSet::with_capacity(observes.len());
    for name in observes {
        let name = string(name).map_err(bad)?;
        if !is_observation_name(name) || !names.insert(name) {
            return Err(bad("observation names must be valid and unique"));
        }
        if !matches!(name, "args_after" | "stdout") {
            return Err(failed(format!("unsupported_observation: {name:?}")));
        }
    }
    let cases = cases
        .iter()
        .map(|case| {
            let fields = fields(case, &["case_id", "args"]).map_err(bad)?;
            Ok((
                string(&fields["case_id"]).map_err(bad)?,
                inputs(&fields["args"]).map_err(bad)?,
            ))
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    let table = table(&read_revision(out, &unit.id, revision)?, &unit.id)?;
    let after = names.contains("args_after");
    let stdout = names.contains("stdout");
    let mut observed = Vec::with_capacity(cases.len());
    for (id, args) in cases {
        let mut output = if let Some(found) = table.get(&args_key(&args)) {
            if after && found.after_args.is_none()
                || stdout && !found.channels.contains_key("stdout")
            {
                return Err(failed("table observation lacks an observed field"));
            }
            let mut output = found.to_json();
            let fields = output.as_object_mut().expect("observation is an object");
            if !after {
                fields.remove("after");
            }
            if !stdout {
                fields.remove("channels");
            }
            output
        } else {
            let mut absent = json!({"result":{"error":{"kind":"error","message":"not ported"}}});
            if after {
                absent["after"] = Json::Object(Map::from_iter([(
                    "args".into(),
                    Json::Array(args.iter().map(Value::to_json).collect()),
                )]));
            }
            if stdout {
                absent["channels"] = json!({"stdout":{"$bytes":""}});
            }
            absent
        };
        output["case_id"] = json!(id);
        observed.push(output);
    }
    let mut reply = json!({"revision":revision});
    reply["observed"] = Json::Array(observed);
    Ok(reply)
}

fn check(out: &Path, unit: &str, revision: &str) -> RpcResult {
    let bytes = read_revision(out, unit, revision)?;
    let check = match table(&bytes, unit) {
        Ok(_) => json!({"id":"format", "passed":true}),
        Err(RpcError(_, detail)) => json!({"id":"format", "passed":false, "detail":detail}),
    };
    Ok(json!({"checks":[check]}))
}

fn handle(method: &str, params: &Json, manifest: &Json, initialized: &mut bool) -> RpcResult {
    let specific: &[&str] = match method {
        "initialize" => {
            let fields = fields(params, &["protocols"]).map_err(bad)?;
            let offered = array(&fields["protocols"]).map_err(bad)?;
            if *initialized
                || offered.iter().any(|protocol| !protocol.is_string())
                || !offered.iter().any(|p| p == PROTOCOL)
            {
                return Err(bad("expected initialize with an offer of ata-plugin/0"));
            }
            *initialized = true;
            return Ok(
                json!({"protocol":PROTOCOL,"name":manifest["name"],"version":manifest["version"],"roles":manifest["roles"]}),
            );
        }
        "shutdown" => {
            fields(params, &[]).map_err(bad)?;
            if !*initialized {
                return Err(bad("initialize must be called first"));
            }
            return Ok(Json::Null);
        }
        "source.discover" => &[],
        "source.revision" | "target.scaffold" | "target.revision" | "target.prepare" => &["unit"],
        "source.record" => &["units"],
        "target.run" => &["unit", "revision", "observes", "cases"],
        "target.check" => &["unit", "revision"],
        _ => return Err(RpcError(-32601, format!("unknown method {method:?}"))),
    };
    if !*initialized {
        return Err(bad("initialize must be called first"));
    }
    let target = method.starts_with("target.");
    let mut names = vec!["role", "root"];
    if target {
        names.push("out");
    }
    names.extend_from_slice(specific);
    fields(params, &names).map_err(bad)?;
    let role = if target { "fake-dst" } else { "fake-src" };
    if params["role"] != role {
        return Err(bad(format!("expected role {role}")));
    }
    let root = absolute(&params["root"])?;
    if !target {
        return match method {
            "source.discover" => discover(root),
            "source.revision" => {
                let unit = string(&params["unit"]).map_err(bad)?;
                Ok(json!({"revision":source_revision(entry(&program(root)?, unit)?)?}))
            }
            "source.record" => record(root, array(&params["units"]).map_err(bad)?),
            _ => unreachable!("source method was selected above"),
        };
    }
    let out = absolute(&params["out"])?;
    match method {
        "target.scaffold" => scaffold(out, &Unit::from_json(&params["unit"]).map_err(bad)?),
        "target.revision" | "target.prepare" => {
            let unit = string(&params["unit"]).map_err(bad)?;
            Ok(json!({"revision":digest(read(&out.join(filename(unit)))?)}))
        }
        "target.run" => run(
            out,
            &Unit::from_json(&params["unit"]).map_err(bad)?,
            string(&params["revision"]).map_err(bad)?,
            array(&params["observes"]).map_err(bad)?,
            array(&params["cases"]).map_err(bad)?,
        ),
        "target.check" => check(
            out,
            string(&params["unit"]).map_err(bad)?,
            string(&params["revision"]).map_err(bad)?,
        ),
        _ => unreachable!("target method was selected above"),
    }
}

fn request(line: &str) -> Result<Json, RpcError> {
    let line = line
        .strip_suffix('\n')
        .ok_or_else(|| bad("a request must end with LF"))?;
    let request = parse_strict(line).map_err(bad)?;
    fields(&request, &["jsonrpc", "id", "method", "params"]).map_err(bad)?;
    if request["jsonrpc"] != "2.0"
        || !(request["id"].is_u64()
            || request["id"].is_i64()
            || request["id"].is_string()
            || request["id"].is_null())
    {
        return Err(bad("invalid JSON-RPC version or id"));
    }
    string(&request["method"]).map_err(bad)?;
    Ok(request)
}

fn serve(mut stdin: impl BufRead, mut stdout: impl Write) -> io::Result<()> {
    let manifest = parse_strict(MANIFEST).expect("embedded manifest is valid JSON");
    let mut initialized = false;
    let mut line = String::new();
    loop {
        line.clear();
        if stdin.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut id = Json::Null;
        let mut shutdown = false;
        let result = request(&line).and_then(|mut request| {
            id = request["id"].take();
            let method = request["method"].as_str().expect("method was checked");
            shutdown = method == "shutdown";
            handle(method, &request["params"], &manifest, &mut initialized)
        });
        let mut reply = json!({"jsonrpc":"2.0"});
        reply["id"] = id;
        match result {
            Ok(result) => reply["result"] = result,
            Err(RpcError(code, message)) => {
                shutdown = false;
                reply["error"] = json!({"code":code,"message":message});
            }
        }
        serde_json::to_writer(&mut stdout, &reply)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
        if shutdown {
            return Ok(());
        }
    }
}

fn main() -> io::Result<()> {
    serve(io::stdin().lock(), io::stdout().lock())
}
