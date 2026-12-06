use std::collections::BTreeMap;

use ata_types::{
    idl::{Idl, SCHEMA as IDL_SCHEMA},
    json::serde_json::{Value as Json, json},
    trace::{Case, Observation},
    value::{Data, Value},
};

use crate::wire;

const SCHEMA: &str = "urn:ata-protocol:schema:scenario:draft-0";
const POINT: &str = "after-call";
pub(crate) const COMPONENTS: [&str; 4] = ["result", "args_after", "stdout", "x-kwargs-after"];
pub(crate) const OBSERVES: [&str; 2] = ["args_after", "stdout"];

pub(crate) fn observes() -> Vec<String> {
    OBSERVES.map(str::to_owned).into()
}

pub(crate) fn idl(units: &[Json]) -> Result<Idl, String> {
    let function_units = units
        .iter()
        .map(|unit| {
            wire::text(unit, "unit id")?;
            Ok(json!({
                "id": unit, "kind": "function",
                "params": [{"name":"call", "type":{"type":"x-call-map"}}],
                "returns": {"type":"x-call-result"}
            }))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Idl::from_json(&json!({"schema":IDL_SCHEMA, "units":function_units}))
        .map_err(|err| err.to_string())
}

pub(crate) struct Scenario {
    id: String,
    body: Json,
    input: Value,
}

impl Scenario {
    fn parse(row: &[u8]) -> Result<Self, String> {
        let mut row = wire::parse(row)?;
        let fields = wire::fields(&row, &["scenario_id", "body"], &[], false)?;
        let id = wire::text(&fields["scenario_id"], "scenario_id")?.to_owned();
        let body = row["body"].take();
        let members = wire::fields(&body, &["steps", "points"], &[], false)?;
        let [step] = wire::list(&members["steps"], "steps")? else {
            return Err("trace adapter requires exactly one call step".into());
        };
        let step = wire::fields(step, &["action", "input"], &[], false)?;
        if step["action"] != "call" || members["points"] != points() {
            return Err("trace adapter requires a call with the four after-call components in profile order".into());
        }
        let expected_id = wire::json_digest(&body)?;
        if id != expected_id {
            return Err(format!(
                "scenario_id {id} does not match body digest {expected_id}"
            ));
        }
        let input = Value::from_json(&body["steps"][0]["input"]).map_err(|err| err.to_string())?;
        input_fields(&input)?;
        // Ensure the typed input can reconstruct the very same scenario during replay.
        if input.to_json() != body["steps"][0]["input"] {
            return Err("scenario call input must use canonical ADR-015 values".into());
        }
        // Keep the submitted body intact. Moving it into the RPC request leaves the input
        // and id available to adapt its reply.
        Ok(Self { id, body, input })
    }

    pub(crate) fn replay(args: Vec<Value>) -> Result<Self, String> {
        let [input] =
            <[_; 1]>::try_from(args).map_err(|_| "adapter case must have one call map")?;
        input_fields(&input)?;
        let body = json!({"steps":[{"action":"call", "input":input.to_json()}], "points":points()});
        let id = wire::json_digest(&body)?;
        Ok(Self { id, body, input })
    }

    pub(crate) fn case(self, observation: Observation) -> Case {
        Case {
            args: vec![self.input],
            observation,
            extensions: BTreeMap::from([("x-scenario-id".into(), json!(self.id).to_string())]),
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }
}

fn points() -> Json {
    json!({POINT:{"after_step":0, "components":COMPONENTS}})
}

fn input_fields(input: &Value) -> Result<&str, String> {
    let Data::Map(entries) = &input.data else {
        return Err("call must be a map of fn, args and optional kwargs".into());
    };
    let mut function = None;
    let mut args = false;
    for (key, value) in entries {
        match (&key.data, &value.data) {
            (Data::String(key), Data::String(value)) if key == "fn" => {
                function = Some(value.as_str())
            }
            (Data::String(key), Data::List(_)) if key == "args" => args = true,
            (Data::String(key), Data::Map(values)) if key == "kwargs" && string_keys(values) => (),
            _ => return Err("call must be a map of fn, args and optional kwargs".into()),
        }
    }
    function
        .filter(|_| args)
        .ok_or_else(|| "call requires fn and args".into())
}

fn string_keys(values: &[(Value, Value)]) -> bool {
    values
        .iter()
        .all(|(key, _)| matches!(key.data, Data::String(_)))
}

pub(crate) fn pool(bytes: &[u8]) -> Result<Vec<Scenario>, String> {
    let mut lines = bytes.split(|&byte| byte == b'\n').peekable();
    let mut scenarios = Vec::new();
    let mut number = 0;
    while let Some(line) = lines.next() {
        number += 1;
        if line.is_empty() && lines.peek().is_none() {
            break;
        }
        let scenario = Scenario::parse(line).map_err(|err| format!("line {number}: {err}"))?;
        scenarios.push(scenario);
    }
    if scenarios.is_empty() {
        return Err("scenario pool must contain at least one call".into());
    }
    Ok(scenarios)
}

pub(crate) type Batch = Vec<Option<Result<Observation, String>>>;

pub(crate) fn run(
    scenarios: &mut [Scenario],
    execute: impl FnOnce(Json, &dyn Fn(Json) -> Result<Batch, String>) -> Result<Batch, String>,
) -> Result<Batch, String> {
    let mut ids = BTreeMap::new();
    let mut requests = Vec::with_capacity(scenarios.len());
    let mut inputs = Vec::with_capacity(scenarios.len());
    for (index, Scenario { id, body, input }) in scenarios.iter_mut().enumerate() {
        if ids.insert(id.as_str(), index).is_some() {
            return Err(format!(
                "duplicate scenario {id} cannot become a distinct trace case"
            ));
        }
        let mut request = json!({"scenario_id":id});
        request["body"] = body.take();
        requests.push(request);
        inputs.push(&*input);
    }
    let mut params = json!({});
    params["scenarios"] = Json::Array(requests);
    execute(params, &|result| decode_batch(result, &inputs, &ids))
}

fn decode_batch(
    mut result: Json,
    inputs: &[&Value],
    ids: &BTreeMap<&str, usize>,
) -> Result<Batch, String> {
    wire::fields(&result, &["observations", "failures"], &[], true)?;
    let mut batch = std::iter::repeat_with(|| None)
        .take(inputs.len())
        .collect::<Vec<_>>();
    for (key, required) in [
        (
            "observations",
            &["schema", "scenario_id", "point", "observation"][..],
        ),
        ("failures", &["scenario_id", "reason"][..]),
    ] {
        let Json::Array(records) = result[key].take() else {
            return Err(format!("{key} must be an array"));
        };
        let mut previous = None;
        for mut record in records {
            let fields = wire::fields(&record, required, &[], true)?;
            let id = wire::text(&fields["scenario_id"], "scenario_id")?;
            let index = *ids
                .get(id)
                .ok_or_else(|| format!("driver returned unknown scenario {id}"))?;
            if batch[index].is_some() || previous.is_some_and(|previous| index <= previous) {
                return Err(format!(
                    "driver returned repeated or out-of-order scenario {id}"
                ));
            }
            previous = Some(index);
            let observed = if key == "failures" {
                Err(wire::text(&fields["reason"], "failure reason")?.to_owned())
            } else {
                if fields["schema"] != SCHEMA || fields["point"] != POINT {
                    return Err(format!(
                        "scenario {id}: expected a draft-0 {POINT} observation"
                    ));
                }
                Ok(observation(inputs[index], record["observation"].take())?)
            };
            batch[index] = Some(observed);
        }
    }
    Ok(batch)
}

fn observation(input: &Value, mut components: Json) -> Result<Observation, String> {
    let parts = wire::fields(&components, &COMPONENTS, &[], false)?;
    let decode = |key: &str| Value::from_json(&parts[key]).map_err(|err| format!("{key}: {err}"));
    let args = decode("args_after")?;
    let kwargs = decode("x-kwargs-after")?;
    let stdout = decode("stdout")?;
    if !matches!(args.data, Data::List(_))
        || !matches!(&kwargs.data, Data::Map(values) if string_keys(values))
        || !matches!(stdout.data, Data::Bytes(_))
    {
        return Err(
            "after-call observation requires a positional list, a keyword map and stdout bytes"
                .into(),
        );
    }
    let mut observed = Observation::from_json(&json!({"result":components["result"].take()}), &[])
        .map_err(|err| err.to_string())?;
    let string = |text: &str| Value {
        data: Data::String(text.into()),
        native: None,
    };
    let function = string(input_fields(input)?);
    observed.after_args = Some(vec![Value {
        data: Data::Map(vec![
            (string("fn"), function),
            (string("args"), args),
            (string("kwargs"), kwargs),
        ]),
        native: None,
    }]);
    observed.channels.insert("stdout".into(), stdout);
    Ok(observed)
}

#[cfg(test)]
mod tests;
