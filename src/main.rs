mod gate;

use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ServerCapabilities, ServerConfig},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
};
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Scope {
    target: String,
    revision: String,
}

impl Scope {
    fn validate(&self) -> Result<(), ErrorData> {
        if valid_id(&self.target) && valid_id(&self.revision) {
            Ok(())
        } else {
            Err(ErrorData::invalid_params(
                "Invalid target or revision",
                None,
            ))
        }
    }
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

#[derive(Clone)]
struct RolloutServer {
    gate: Arc<Mutex<gate::Gate>>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl RolloutServer {
    fn new(gate: gate::Gate) -> Self {
        Self {
            gate: Arc::new(Mutex::new(gate)),
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Recall verified deployment health for the target and revision.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn recall_health(
        &self,
        Parameters(scope): Parameters<Scope>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(scope, gate::Gate::read).await
    }

    #[tool(
        description = "Record a simulated rollout only if AGT authorizes it using current evidence.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn record_rollout(
        &self,
        Parameters(scope): Parameters<Scope>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run(scope, gate::Gate::write).await
    }

    async fn run(
        &self,
        scope: Scope,
        operation: fn(&mut gate::Gate, &str, &str) -> GateResult,
    ) -> Result<CallToolResult, ErrorData> {
        scope.validate()?;
        let gate = Arc::clone(&self.gate);
        let decision = tokio::task::spawn_blocking(move || {
            let mut gate = gate.lock().map_err(|e| e.to_string())?;
            operation(&mut gate, &scope.target, &scope.revision).map_err(|e| e.to_string())
        })
        .await
        .map_err(unavailable)?
        .map_err(unavailable)?;
        let denied = decision.status == "denied";
        let payload = serde_json::to_value(decision).map_err(unavailable)?;
        if denied {
            Ok(CallToolResult::structured_error(payload))
        } else {
            Ok(CallToolResult::structured(payload))
        }
    }
}

type GateResult = Result<gate::Decision, Box<dyn Error>>;

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RolloutServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

fn unavailable(error: impl std::fmt::Display) -> ErrorData {
    eprintln!("agent-audit: {error}");
    ErrorData::internal_error("Evidence gate unavailable", None)
}

fn unix_now() -> Result<i64, Box<dyn Error>> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let usage =
        "Usage: agent-audit init-demo <db> | admit <db> <target> <revision> <receipt> | serve <db>";
    match args.as_slice() {
        [command, db] if command == "init-demo" => gate::seed_demo(Path::new(db), unix_now()?)?,
        [command, db, target, revision, receipt] if command == "admit" => {
            let id = |arg: &std::ffi::OsStr| -> Result<String, Box<dyn Error>> {
                arg.to_str()
                    .filter(|s| valid_id(s))
                    .map(str::to_owned)
                    .ok_or_else(|| "Invalid target, revision or receipt".into())
            };
            gate::admit(
                Path::new(db),
                &id(target)?,
                &id(revision)?,
                &id(receipt)?,
                unix_now()?,
            )?
            .map_err(|reason| format!("Claim not admitted: {reason}"))?;
        }
        [command, db] if command == "serve" => {
            let path = PathBuf::from(db);
            RolloutServer::new(gate::Gate::open(&path)?)
                .serve(rmcp::transport::stdio())
                .await?
                .waiting()
                .await?;
        }
        _ => return Err(usage.into()),
    }
    Ok(())
}
