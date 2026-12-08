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
    Context,
    Propose,
    Gate,
    Status,
}

impl Tool {
    const ALL: [Self; 9] = [
        Self::Init,
        Self::Discover,
        Self::Record,
        Self::Scaffold,
        Self::Verify,
        Self::Context,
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
            Self::Context => "ata_context",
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
                "Discover units and commit their ids.",
                object(json!({}), &[]),
            ),
            Self::Record => (
                "Record the named units, or all discovered units if omitted.",
                object(json!({"units":{"type":"array", "items":string()}}), &[]),
            ),
            Self::Scaffold => ("Scaffold a target unit.", unit()),
            Self::Verify => (
                "Replay a unit's baseline and report any differences.",
                unit(),
            ),
            Self::Context => (
                "Call first. Returns the ATA context envelope for a unit. Tool contributions are suggestions, not decisions.",
                unit(),
            ),
            Self::Propose => (
                "Submit a candidate migration contract for user review (set-contract).",
                object(
                    json!({
                        "unit":string(),
                        "contract":{"type":"string", "description":"The contract document as JSON text."},
                        "reason":string(),
                    }),
                    &["unit", "contract", "reason"],
                ),
            ),
            Self::Gate => ("Run the verification gate and record its outcome.", unit()),
            Self::Status => (
                "Report current migration status for one unit or the entire session.",
                object(json!({"unit":string()}), &[]),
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
            Self::Context => Request::Context(args.unit()?),
            Self::Propose => Request::Propose(ProposeRequest {
                unit: args.required("unit")?,
                contract: args.required("contract")?,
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
    Context(UnitRequest),
    Propose(ProposeRequest),
    Gate(UnitRequest),
    Status(StatusRequest),
}

impl Request {
    fn run(self, repo: &Path) -> Result<Json, ApiError> {
        if let Self::Init(request) = self {
            let runtime = ata_runtime::init(repo.to_owned(), request)?;
            return Ok(json!({"session":{"out": runtime.session().out}}));
        }
        let mut runtime = ata_runtime::open(repo.to_owned())?;
        runtime.restrict_to_agent();
        Ok(match self {
            Self::Init(_) => unreachable!(),
            Self::Discover => wire::discover(&runtime.api().discover()?),
            Self::Record(request) => {
                let result = runtime.api().record(request)?;
                let recorded: Vec<_> = result
                    .recorded
                    .into_iter()
                    .map(|entry| json!({"unit":entry.unit}))
                    .collect();
                let pending: Vec<_> = result
                    .pending
                    .into_iter()
                    .map(|entry| json!({"unit":entry.unit, "proposal":entry.proposal}))
                    .collect();
                json!({"recorded":recorded, "pending":pending})
            }
            Self::Scaffold(request) => wire::scaffold(&runtime.api().scaffold(request)?),
            Self::Verify(request) => {
                json!({"report":wire::comparison(&runtime.agent_verify(request)?)})
            }
            Self::Context(request) => runtime.context(request)?,
            Self::Propose(request) => {
                let proposal = runtime.api().propose(request)?.proposal;
                json!({"proposal":{"id":proposal.id,"action":proposal.action}})
            }
            Self::Gate(request) => json!({"passed":runtime.api().gate(request)?.event.passed}),
            Self::Status(request) => {
                let units: Vec<_> = runtime
                    .agent_status(request)?
                    .into_iter()
                    .map(|state| {
                        json!({
                            "unit":state.unit,
                            "status":wire::unit_status(state.status),
                            "phase":if state.review { "review" } else { "work" },
                            "last_gate":state.last_gate,
                        })
                    })
                    .collect();
                json!({"units":units})
            }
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

const REVIEW_REQUIRED: &str = "A proposal awaits a user decision. Only ata_context, ata_status and ata_propose are available in review.";

// Kernel/user diagnostics can contain raw subprocess output or private evidence addresses.
fn agent_error(error: ApiError) -> ApiError {
    let message = match error.code {
        ErrorCode::NoSession => "Initialize a migration session first.",
        ErrorCode::AlreadyInitialized => "The migration session already exists.",
        ErrorCode::UnknownUnit => "The unit has not been discovered.",
        ErrorCode::NotRecorded => "The unit does not have a trusted recording.",
        ErrorCode::RoleFailure => "A tool operation failed. See the user-facing ATA diagnostics.",
        ErrorCode::UnsupportedObservation => {
            "The tool cannot produce an observation the recording requires."
        }
        ErrorCode::InvalidStateFile => "The migration state is inconsistent.",
        ErrorCode::UnverifiableHistory => "The migration history cannot be authenticated.",
        ErrorCode::Locked => "Another operation is using the migration state.",
        ErrorCode::ReviewRequired => REVIEW_REQUIRED,
        ErrorCode::InvalidRequest => "The migration operation rejected the request.",
        ErrorCode::UnknownProposal => "The proposal does not exist.",
        ErrorCode::ProposalChanged => "The proposal changed.",
        ErrorCode::AlreadyDecided => "The proposal already has a decision.",
        ErrorCode::StorageFailure => "ATA could not read or write the migration state.",
    };
    ApiError {
        code: error.code,
        message: message.into(),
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
    let (data, is_error) = match tool.request(args) {
        Ok(request) => match request.run(repo) {
            Ok(data) => (data, false),
            Err(error) => (wire::error(&agent_error(error)), true),
        },
        Err(error) => (wire::error(&error), true),
    };
    let text = canonical_json(&data).map_err(|error| RpcError::new(-32603, error))?;
    let mut result = json!({"content":[{"type":"text", "text":text}], "isError":is_error});
    if matches!(tool, Tool::Context) && !is_error {
        result["structuredContent"] = data;
    }
    Ok(result)
}
