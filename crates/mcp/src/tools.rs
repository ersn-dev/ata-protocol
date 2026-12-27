//! MCP tool catalog: schemas, argument parsing, project resolution, and dispatch to the kernel API.

use std::path::{Path, PathBuf};

use ata_runtime::response;
use ata_types::api::{
    AddInputsRequest, AgentKernelApi, ApiError, ErrorCode, ProposeContractRequest,
    ProposeRemovalRequest, RecordRequest, StatusRequest, UnitInputs, UnitRequest,
};
use ata_types::confidence::ConfidenceRequest;
use ata_types::json::canonical_json;
use ata_types::scenario::Scenario;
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
    AddInputs,
    ProposeRemoval,
    Files,
    Compare,
    Context,
    ProposeContract,
    Gate,
    Status,
    Confidence,
}

impl Tool {
    const ALL: [Self; 11] = [
        Self::Discover,
        Self::Record,
        Self::AddInputs,
        Self::ProposeRemoval,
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
            Self::AddInputs => "ata_add_inputs",
            Self::ProposeRemoval => "ata_propose_removal",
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
                "Record the named units, or all discovered units if omitted. Units in `without_inputs` need `ata_add_inputs`, or after a recovery inputs in their pool file. A changed original becomes a proposal (`pending`) for the user to decide at the end; keep working.",
                object(
                    json!({"units":{"type":"array", "items":string()}}),
                    &[],
                    dynamic_project,
                ),
            ),
            Self::AddInputs => (
                "Add inputs to a unit and record their results on the original. Needs no approval.",
                object(
                    json!({
                        "unit":string(),
                        "inputs":{
                            "type":"array",
                            "minItems":1,
                            "items":{"type":"object"},
                            "description":"Scenario bodies with `steps` and `points`, without `scenario_id`.",
                        },
                    }),
                    &["unit", "inputs"],
                    dynamic_project,
                ),
            ),
            Self::ProposeRemoval => (
                "Propose to remove recorded inputs. They count until the proposal is approved, at once (`in_effect`) only under a decision mode that covers it. Never wait for the user; keep working.",
                object(
                    json!({
                        "unit":string(),
                        "scenario_ids":{"type":"array", "minItems":1, "items":string()},
                        "reason":string(),
                    }),
                    &["unit", "scenario_ids", "reason"],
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
                "Propose a migration contract (set-contract). It has an effect only when approved, at once (`in_effect`) under a decision mode that covers it. Never wait: keep working; the user decides at the end.",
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
            Self::Gate => (
                "Run the verification gate and record its outcome. A waiting proposal does not stop it; `summary` and `decisions` say what was accepted and what waits.",
                unit(),
            ),
            Self::Status => (
                "Show the migration status, its reasons, and who accepted what (`decisions`) for one or all units.",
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
            Self::AddInputs => Request::AddInputs(AddInputsRequest {
                units: vec![UnitInputs {
                    unit: args.required("unit")?,
                    scenarios: args.scenarios("inputs")?,
                }],
            }),
            Self::ProposeRemoval => Request::ProposeRemoval(ProposeRemovalRequest {
                unit: args.required("unit")?,
                scenario_ids: args.required("scenario_ids")?,
                reason: args.required("reason")?,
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
    AddInputs(AddInputsRequest),
    ProposeRemoval(ProposeRemovalRequest),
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
        Request::AddInputs(request) => response::agent_add_inputs(&api.agent_add_inputs(request)?),
        Request::ProposeRemoval(request) => {
            response::agent_propose(&api.agent_propose_removal(request)?)
        }
        Request::Files(request) => response::files(&api.agent_files(request)?),
        Request::Compare(request) => {
            json!({"comparison": response::comparison(&api.agent_compare(request)?)})
        }
        Request::Context(_) => unreachable!("context requires runtime envelope composition"),
        Request::ProposeContract(request) => {
            response::agent_propose(&api.agent_propose_contract(request)?)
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

    fn scenarios(&mut self, name: &str) -> Result<Vec<Scenario>, ApiError> {
        self.required::<Vec<Json>>(name)?
            .into_iter()
            .enumerate()
            .map(|(index, body)| {
                Scenario::from_body(body)
                    .map_err(|error| invalid(format!("argument {name:?}[{index}]: {error}")))
            })
            .collect()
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
mod tests {
    use ata_types::{
        api::{
            AgentAddedInputs, AgentGateResponse, AgentInputs, AgentPendingUnit,
            AgentProposalSummary, AgentRecordResponse, AgentSnapshot, AgentUnitState,
            DiscoverResponse, FilesResponse, UnitStatus,
        },
        compare::CompareReport,
        state::Action,
    };

    use super::*;

    struct FakeAgentKernel;

    impl AgentKernelApi for FakeAgentKernel {
        fn agent_discover(&mut self) -> Result<DiscoverResponse, ApiError> {
            Ok(DiscoverResponse {
                units: vec![ata_types::sides::DiscoveredUnit {
                    id: "u".into(),
                    source: "src".into(),
                }],
            })
        }

        fn agent_record(&mut self, _: RecordRequest) -> Result<AgentRecordResponse, ApiError> {
            Ok(AgentRecordResponse {
                recorded: vec![ata_types::api::AgentRecordedUnit {
                    unit: "u".into(),
                    proposal: None,
                }],
                pending: vec![AgentPendingUnit {
                    rejected_before: None,
                    unit: "u".into(),
                    proposal: "p-1".into(),
                    reason: "the original changed; restore it".into(),
                }],
                unchanged: Vec::new(),
                without_inputs: Vec::new(),
            })
        }

        fn agent_add_inputs(
            &mut self,
            request: AddInputsRequest,
        ) -> Result<Vec<AgentAddedInputs>, ApiError> {
            Ok(request
                .units
                .into_iter()
                .map(|entry| AgentAddedInputs {
                    unit: entry.unit,
                    added: entry.scenarios.len() as u64,
                    known: 0,
                })
                .collect())
        }

        fn agent_propose_removal(
            &mut self,
            request: ProposeRemovalRequest,
        ) -> Result<AgentProposalSummary, ApiError> {
            assert_eq!(request.scenario_ids, ["sha256:a"]);
            Ok(AgentProposalSummary {
                rejected_before: None,
                id: "p-3".into(),
                action: Action::RemoveInputs,
                mode: None,
            })
        }

        fn agent_files(&mut self, _: UnitRequest) -> Result<FilesResponse, ApiError> {
            Ok(FilesResponse {
                files: vec!["u.py".into()],
            })
        }

        fn agent_compare(&mut self, _: UnitRequest) -> Result<CompareReport, ApiError> {
            Err(ApiError {
                code: ErrorCode::SideFailure,
                message: "A tool operation failed. See the user-facing ATA diagnostics.".into(),
            })
        }

        fn agent_inputs(&mut self, _: UnitRequest) -> Result<AgentInputs, ApiError> {
            unreachable!("no tool lists inputs")
        }

        fn agent_snapshot(&mut self, _: UnitRequest) -> Result<AgentSnapshot, ApiError> {
            unreachable!()
        }

        fn agent_propose_contract(
            &mut self,
            _: ProposeContractRequest,
        ) -> Result<AgentProposalSummary, ApiError> {
            Ok(AgentProposalSummary {
                rejected_before: None,
                id: "p-2".into(),
                action: Action::SetContract,
                mode: None,
            })
        }

        fn agent_gate(&mut self, _: UnitRequest) -> Result<AgentGateResponse, ApiError> {
            Ok(AgentGateResponse {
                passed: true,
                reasons: Vec::new(),
                requires_human: false,
                next_command: None,
                decisions: Default::default(),
                hidden_not_counted: true,
            })
        }

        fn agent_status(&mut self, _: StatusRequest) -> Result<Vec<AgentUnitState>, ApiError> {
            Ok(vec![AgentUnitState {
                unit: "u".into(),
                source: "src".into(),
                status: UnitStatus::Recorded,
                reasons: vec!["historical baseline is unauthenticated".into()],
                decisions: Default::default(),
                requires_human: true,
                next_command: Some("ata recover".into()),
                last_gate: Some(false),
            }])
        }

        fn agent_confidence(
            &mut self,
            _: ConfidenceRequest,
        ) -> Result<ata_types::confidence::ConfidenceResponse, ApiError> {
            Ok(ata_types::confidence::ConfidenceResponse {
                units: vec![ata_types::confidence::ConfidenceSummary {
                    version: ata_types::confidence::CONFIDENCE_VERSION.into(),
                    unit: "u".into(),
                    level: ata_types::confidence::ConfidenceLevel::None,
                    gate_passed: None,
                    outputs_matched: 0,
                    outputs_total: 0,
                    outputs_not_run: 0,
                    ran_independently: ata_types::confidence::IndependenceVerdict::Unknown,
                    independence_evidence: Vec::new(),
                    components: None,
                }],
            })
        }
    }

    #[test]
    fn mcp_tool_list_omits_user_only_operations() {
        let pinned = list(&ProjectMode::Pinned(PathBuf::from(".")));
        let names: Vec<_> = pinned["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                assert!(t["inputSchema"]["properties"].get("project").is_none());
                t["name"].as_str().unwrap()
            })
            .collect();
        assert!(!names.contains(&"ata_init"));
        assert!(!names.contains(&"ata_decide"));
        assert!(!names.contains(&"ata_recover"));
        assert!(!names.contains(&"ata_snapshot"));
        assert!(names.contains(&"ata_confidence"));
        assert!(names.contains(&"ata_add_inputs"));
        assert!(names.contains(&"ata_propose_removal"));
        assert_eq!(names.len(), 11);

        let dynamic = list(&ProjectMode::Dynamic(PathBuf::from(".")));
        for tool in dynamic["tools"].as_array().unwrap() {
            assert_eq!(
                tool["inputSchema"]["properties"]["project"]["type"],
                "string"
            );
            assert!(
                !tool["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v == "project")
            );
        }
    }

    #[test]
    fn execute_dispatches_redacted_responses_and_pre_sanitized_errors() {
        let mut api = FakeAgentKernel;
        let ask = json!({"mode": "ask", "mode_changes": [], "accepted": [], "undecided": []});
        assert_eq!(
            execute(&mut api, Request::Record(RecordRequest { units: None })).unwrap(),
            json!({
                "recorded": [{"unit": "u"}],
                "pending": [{
                    "unit": "u",
                    "proposal": "p-1",
                    "reason": "the original changed; restore it",
                }],
                "unchanged": [],
                "without_inputs": [],
            })
        );
        assert_eq!(
            execute(&mut api, Request::Gate(UnitRequest { unit: "u".into() })).unwrap(),
            json!({
                "passed": true,
                "summary": "Passed. Hidden results are not counted here.",
                "decisions": ask,
            })
        );
        assert_eq!(
            execute(&mut api, Request::Status(StatusRequest { unit: None })).unwrap(),
            json!({
                "units": [{
                    "unit": "u",
                    "source": "src",
                    "status": "recorded",
                    "decisions": ask,
                    "reasons": ["historical baseline is unauthenticated"],
                    "requires_human": true,
                    "next_command": "ata recover",
                    "last_gate": false,
                }]
            })
        );
        let err =
            execute(&mut api, Request::Compare(UnitRequest { unit: "u".into() })).unwrap_err();
        assert_eq!(err.code, ErrorCode::SideFailure);
        assert_eq!(
            err.message,
            "A tool operation failed. See the user-facing ATA diagnostics."
        );
    }
    fn request(tool: Tool, arguments: Json) -> Result<Request, ApiError> {
        let Json::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        tool.request(Arguments(arguments))
    }

    #[test]
    fn input_tools_parse_bodies_and_never_ask_the_agent_to_stop() {
        let body = |input: Json| {
            json!({
                "steps": [{"action": "call", "input": input}],
                "points": {"p": {"after_step": 0, "components": ["result"]}},
            })
        };
        let mut api = FakeAgentKernel;
        let add = request(
            Tool::AddInputs,
            json!({"unit": "u", "inputs": [body(json!(1)), body(json!(2))]}),
        )
        .unwrap();
        assert_eq!(
            execute(&mut api, add).unwrap(),
            json!({"units": [{"unit": "u", "added": 2, "known": 0}]})
        );
        let removal = request(
            Tool::ProposeRemoval,
            json!({"unit": "u", "scenario_ids": ["sha256:a"], "reason": "wrong"}),
        )
        .unwrap();
        assert_eq!(
            execute(&mut api, removal).unwrap(),
            json!({"proposal": {"id": "p-3", "action": "remove-inputs"}, "in_effect": false})
        );

        let Err(err) = request(
            Tool::AddInputs,
            json!({"unit": "u", "inputs": [body(json!(1)), {"steps": []}]}),
        ) else {
            panic!("an invalid body was accepted");
        };
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert!(
            err.message.starts_with("argument \"inputs\"[1]: "),
            "{}",
            err.message
        );
        assert!(
            request(
                Tool::ProposeRemoval,
                json!({"unit": "u", "scenario_ids": ["a"]})
            )
            .is_err()
        );
    }
}
