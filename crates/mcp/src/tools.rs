use std::path::{Path, PathBuf};

use ata_runtime::response;
use ata_types::api::{
    AgentKernelApi, ApiError, ErrorCode, ProposeContractRequest, RecordRequest, StatusRequest,
    UnitRequest,
};
use ata_types::confidence::ConfidenceRequest;
use ata_types::json::canonical_json;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json, json};

use crate::{ProjectMode, RpcError};

pub(super) struct ContextDelivery {
    pub(super) unit: String,
    pub(super) text: String,
}

pub(super) struct CallOutput {
    pub(super) result: Json,
    pub(super) delivery: Option<ContextDelivery>,
}

#[derive(Clone, Copy)]
enum Tool {
    Discover,
    Record,
    Files,
    Compare,
    Context,
    ProposeContract,
    Gate,
    Status,
    Confidence,
}

impl Tool {
    const ALL: [Self; 9] = [
        Self::Discover,
        Self::Record,
        Self::Files,
        Self::Compare,
        Self::Context,
        Self::ProposeContract,
        Self::Gate,
        Self::Status,
        Self::Confidence,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Discover => "ata_discover",
            Self::Record => "ata_record",
            Self::Files => "ata_files",
            Self::Compare => "ata_compare",
            Self::ProposeContract => "ata_propose_contract",
            Self::Context => "ata_context",
            Self::Gate => "ata_gate",
            Self::Status => "ata_status",
            Self::Confidence => "ata_confidence",
        }
    }

    fn describe(self, dynamic_project: bool) -> Json {
        let string = || json!({"type":"string"});
        let unit = || object(json!({"unit":string()}), &["unit"], dynamic_project);
        let (description, schema) = match self {
            Self::Discover => (
                "Discover units and commit their ids.",
                object(json!({}), &[], dynamic_project),
            ),
            Self::Record => (
                "Record the named units, or all discovered units if omitted.",
                object(
                    json!({"units":{"type":"array", "items":string()}}),
                    &[],
                    dynamic_project,
                ),
            ),
            Self::Files => (
                "List the target files of a unit in the target workspace; creates no files.",
                unit(),
            ),
            Self::Compare => (
                "Build the target and compare it with the recorded baseline; the result is not authoritative.",
                unit(),
            ),
            Self::Context => (
                "Call first. Returns the agent context for a unit. Tool contributions are suggestions, not decisions.",
                unit(),
            ),
            Self::ProposeContract => (
                "Submit a candidate migration contract for user review (set-contract).",
                object(
                    json!({
                        "unit":string(),
                        "contract":{"type":"string", "description":"The contract document as JSON text."},
                        "reason":string(),
                    }),
                    &["unit", "contract", "reason"],
                    dynamic_project,
                ),
            ),
            Self::Gate => ("Run the verification gate and record its outcome.", unit()),
            Self::Status => (
                "Show the migration status and its reasons for one or all units.",
                object(json!({"unit":string()}), &[], dynamic_project),
            ),
            Self::Confidence => (
                "Read-only deterministic v1 confidence summary derived from the latest gate evidence for one or all units.",
                object(json!({"unit":string()}), &[], dynamic_project),
            ),
        };
        let mut tool = json!({"name":self.name(), "description":description, "inputSchema":schema});
        if matches!(self, Self::Context) {
            tool["outputSchema"] =
                serde_json::from_str(include_str!("../../../schemas/agent-context.schema.json"))
                    .expect("embedded agent context schema");
        }
        tool
    }

    fn request(self, mut args: Arguments) -> Result<Request, ApiError> {
        let request = match self {
            Self::Discover => Request::Discover,
            Self::Record => Request::Record(RecordRequest {
                units: args.optional("units")?,
            }),
            Self::Files => Request::Files(args.unit()?),
            Self::Compare => Request::Compare(args.unit()?),
            Self::Context => Request::Context(args.unit()?),
            Self::ProposeContract => Request::ProposeContract(ProposeContractRequest {
                unit: args.required("unit")?,
                contract: args.required("contract")?,
                reason: args.required("reason")?,
            }),
            Self::Gate => Request::Gate(args.unit()?),
            Self::Status => Request::Status(StatusRequest {
                unit: args.optional("unit")?,
            }),
            Self::Confidence => Request::Confidence(ConfidenceRequest {
                unit: args.optional("unit")?,
            }),
        };
        if let Some(name) = args.0.keys().next() {
            return Err(invalid(format!("unknown argument {name:?}")));
        }
        Ok(request)
    }
}

fn object(mut properties: Json, required: &[&str], dynamic_project: bool) -> Json {
    if dynamic_project && let Some(map) = properties.as_object_mut() {
        map.insert(
            "project".into(),
            json!({
                "type": "string",
                "description": "Path to an enrolled project; defaults to the server's working directory.",
            }),
        );
    }
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

// Deliberately excludes init, decide, and recover: only the local user channel may perform them.
enum Request {
    Discover,
    Record(RecordRequest),
    Files(UnitRequest),
    Compare(UnitRequest),
    Context(UnitRequest),
    ProposeContract(ProposeContractRequest),
    Gate(UnitRequest),
    Status(StatusRequest),
    Confidence(ConfidenceRequest),
}

impl Request {
    fn run(self, project: &Path) -> Result<Json, ApiError> {
        let mut agent =
            ata_runtime::open_agent(project.to_owned(), ata_runtime::RuntimeConfig::from_env())?;
        if let Self::Context(request) = self {
            return agent.agent_context(request);
        }
        execute(&mut agent, self)
    }
}

fn execute<A: AgentKernelApi + ?Sized>(api: &mut A, request: Request) -> Result<Json, ApiError> {
    Ok(match request {
        Request::Discover => response::discover(&api.agent_discover()?),
        Request::Record(request) => response::agent_record(&api.agent_record(request)?),
        Request::Files(request) => response::files(&api.agent_files(request)?),
        Request::Compare(request) => {
            json!({"comparison": response::comparison(&api.agent_compare(request)?)})
        }
        Request::Context(_) => unreachable!("context requires runtime envelope composition"),
        Request::ProposeContract(request) => {
            response::agent_propose_contract(&api.agent_propose_contract(request)?)
        }
        Request::Gate(request) => response::agent_gate(&api.agent_gate(request)?),
        Request::Status(request) => response::agent_status(&api.agent_status(request)?),
        Request::Confidence(request) => response::confidence(&api.agent_confidence(request)?),
    })
}

struct Arguments(Map<String, Json>);

impl Arguments {
    fn required<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, ApiError> {
        self.optional(name)?
            .ok_or_else(|| invalid(format!("missing argument {name:?}")))
    }

    fn optional<T: DeserializeOwned>(&mut self, name: &str) -> Result<Option<T>, ApiError> {
        self.0
            .remove(name)
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| invalid(format!("argument {name:?}: {error}")))
    }

    fn unit(&mut self) -> Result<UnitRequest, ApiError> {
        Ok(UnitRequest {
            unit: self.required("unit")?,
        })
    }
}

fn invalid(message: String) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message,
    }
}

pub(super) fn list(mode: &ProjectMode) -> Json {
    let dynamic_project = matches!(mode, ProjectMode::Dynamic(_));
    json!({"tools":Tool::ALL.map(|tool| tool.describe(dynamic_project))})
}

fn resolve_project(mode: &ProjectMode, args: &mut Arguments) -> Result<PathBuf, ApiError> {
    match mode {
        ProjectMode::Pinned(pinned) => {
            if args.0.remove("project").is_some() {
                return Err(invalid(
                    "project is pinned by --project; cannot select another project".into(),
                ));
            }
            Ok(pinned.clone())
        }
        ProjectMode::Dynamic(default_project) => match args.optional::<String>("project")? {
            None => Ok(default_project.clone()),
            Some(raw) => {
                if raw.trim().is_empty() || raw.contains('\0') {
                    return Err(invalid(
                        "argument \"project\" must be a non-empty path".into(),
                    ));
                }
                let path = PathBuf::from(&raw);
                Ok(if path.is_absolute() {
                    path
                } else {
                    default_project.join(path)
                })
            }
        },
    }
}

pub(super) fn call(
    mode: &ProjectMode,
    mut params: Map<String, Json>,
) -> Result<CallOutput, RpcError> {
    let Some(Json::String(name)) = params.remove("name") else {
        return Err(RpcError::invalid_params("tool name must be a string"));
    };
    let tool = Tool::ALL
        .into_iter()
        .find(|tool| tool.name() == name)
        .ok_or_else(|| RpcError::invalid_params(format!("unknown tool {name:?}")))?;
    let mut args = Arguments(match params.remove("arguments") {
        None => Map::new(),
        Some(Json::Object(args)) => args,
        Some(_) => return Err(RpcError::invalid_params("tool arguments must be an object")),
    });
    let mut context_unit = None;
    let (data, is_error) = match resolve_project(mode, &mut args).and_then(|project| {
        let request = tool.request(args)?;
        Ok((project, request))
    }) {
        Ok((project, request)) => {
            if let Request::Context(ref req) = request {
                context_unit = Some(req.unit.clone());
            }
            match request.run(&project) {
                Ok(data) => (data, false),
                Err(error) => (response::agent_error(&error), true),
            }
        }
        Err(error) => (response::agent_error(&error), true),
    };
    let text = canonical_json(&data).map_err(|error| RpcError::new(-32603, error))?;
    let mut result = json!({"content":[{"type":"text", "text":text}], "isError":is_error});
    let delivery = if !is_error && let Some(unit) = context_unit {
        result["structuredContent"] = data;
        Some(ContextDelivery { unit, text })
    } else {
        None
    };
    Ok(CallOutput { result, delivery })
}

#[cfg(test)]
mod tests;
