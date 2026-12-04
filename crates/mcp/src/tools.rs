use std::path::Path;

use ata_runtime::wire;
use ata_types::api::{
    ApiError, ErrorCode, InitRequest, ProposeRequest, RecordRequest, StatusRequest, UnitRequest,
};
use ata_types::json::canonical_json;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json, json};

use crate::{RpcError, RpcResult};

#[derive(Clone, Copy)]
enum Tool {
    Init,
    Discover,
    Record,
    Scaffold,
    Verify,
    Propose,
    Gate,
    Status,
}

impl Tool {
    const ALL: [Self; 8] = [
        Self::Init,
        Self::Discover,
        Self::Record,
        Self::Scaffold,
        Self::Verify,
        Self::Propose,
        Self::Gate,
        Self::Status,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Init => "ata_init",
            Self::Discover => "ata_discover",
            Self::Record => "ata_record",
            Self::Scaffold => "ata_scaffold",
            Self::Verify => "ata_verify",
            Self::Propose => "ata_propose",
            Self::Gate => "ata_gate",
            Self::Status => "ata_status",
        }
    }

    fn describe(self) -> Json {
        let string = || json!({"type":"string"});
        let unit = || object(json!({"unit":string()}), &["unit"]);
        let (description, schema) = match self {
            Self::Init => {
                let role = || {
                    object(
                        json!({"plugin":string(), "role":string()}),
                        &["plugin", "role"],
                    )
                };
                (
                    "Initialize a migration session; out is a repository-relative directory.",
                    object(
                        json!({"source":role(), "target":role(), "out":string()}),
                        &["source", "target", "out"],
                    ),
                )
            }
            Self::Discover => (
                "Discover source units and commit their interfaces.",
                object(json!({}), &[]),
            ),
            Self::Record => (
                "Record the named units, or all discovered units if omitted.",
                object(json!({"units":{"type":"array", "items":string()}}), &[]),
            ),
            Self::Scaffold => ("Scaffold a target unit from its interface.", unit()),
            Self::Verify => (
                "Replay a unit's baseline and report any differences.",
                unit(),
            ),
            Self::Propose => (
                "Request user review of a mismatch or a baseline replacement.",
                object(
                    json!({
                        "unit":string(),
                        "action":{"type":"string", "enum":["accept", "re-record"]},
                        "case_id":{"type":"string", "description":"Required for accept; omit for re-record."},
                        "reason":string(),
                    }),
                    &["unit", "action", "reason"],
                ),
            ),
            Self::Gate => ("Run the verification gate and record its outcome.", unit()),
            Self::Status => (
                "Report current migration status for one unit or the entire session.",
                object(json!({"unit":string()}), &[]),
            ),
        };
        json!({"name":self.name(), "description":description, "inputSchema":schema})
    }

    fn request(self, arguments: Arguments) -> Result<Request, ApiError> {
        let mut args = arguments;
        let request = match self {
            Self::Init => Request::Init(InitRequest {
                source: args.required("source")?,
                target: args.required("target")?,
                out: args.required("out")?,
            }),
            Self::Discover => Request::Discover,
            Self::Record => Request::Record(RecordRequest {
                units: args.optional("units")?,
            }),
            Self::Scaffold => Request::Scaffold(args.unit()?),
            Self::Verify => Request::Verify(args.unit()?),
            Self::Propose => Request::Propose(ProposeRequest {
                unit: args.required("unit")?,
                action: args.required("action")?,
                case_id: args.optional("case_id")?,
                reason: args.required("reason")?,
            }),
            Self::Gate => Request::Gate(args.unit()?),
            Self::Status => Request::Status(StatusRequest {
                unit: args.optional("unit")?,
            }),
        };
        if let Some(name) = args.0.keys().next() {
            return Err(invalid(format!("unknown argument {name:?}")));
        }
        Ok(request)
    }
}

fn object(properties: Json, required: &[&str]) -> Json {
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

// Deliberately excludes decisions: only the CLI user channel can decide.
enum Request {
    Init(InitRequest),
    Discover,
    Record(RecordRequest),
    Scaffold(UnitRequest),
    Verify(UnitRequest),
    Propose(ProposeRequest),
    Gate(UnitRequest),
    Status(StatusRequest),
}

impl Request {
    fn run(self, repo: &Path) -> Result<Json, ApiError> {
        if let Self::Init(request) = self {
            let runtime = ata_runtime::init(repo.to_owned(), request)?;
            return Ok(wire::init(runtime.session()));
        }
        let mut runtime = ata_runtime::open(repo.to_owned())?;
        let api = runtime.api();
        Ok(match self {
            Self::Init(_) => unreachable!(),
            Self::Discover => wire::discover(&api.discover()?),
            Self::Record(request) => wire::record(&api.record(request)?),
            Self::Scaffold(request) => wire::scaffold(&api.scaffold(request)?),
            Self::Verify(request) => wire::verify(&api.verify(request)?),
            Self::Propose(request) => wire::propose(&api.propose(request)?),
            Self::Gate(request) => wire::gate(&api.gate(request)?),
            Self::Status(request) => wire::status(&api.status(request)?),
        })
    }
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

pub(super) fn list() -> Json {
    json!({"tools":Tool::ALL.map(Tool::describe)})
}

pub(super) fn call(repo: &Path, mut params: Map<String, Json>) -> RpcResult {
    let Some(Json::String(name)) = params.remove("name") else {
        return Err(RpcError::invalid_params("tool name must be a string"));
    };
    let tool = Tool::ALL
        .into_iter()
        .find(|tool| tool.name() == name)
        .ok_or_else(|| RpcError::invalid_params(format!("unknown tool {name:?}")))?;
    let args = Arguments(match params.remove("arguments") {
        None => Map::new(),
        Some(Json::Object(args)) => args,
        Some(_) => return Err(RpcError::invalid_params("tool arguments must be an object")),
    });
    let (data, is_error) = match tool.request(args).and_then(|request| request.run(repo)) {
        Ok(data) => (data, false),
        Err(error) => (wire::error(&error), true),
    };
    let text = canonical_json(&data).map_err(|error| RpcError::new(-32603, error))?;
    Ok(json!({"content":[{"type":"text", "text":text}], "isError":is_error}))
}
