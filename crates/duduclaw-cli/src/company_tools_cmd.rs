//! Operator client for the gateway's authenticated company-tools RPCs.
use clap::{Subcommand, ValueEnum};
use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_gateway::protocol::WsFrame;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

pub const OPERATOR_COMMANDS: &[duduclaw_core::OperatorCommand] =
    &[duduclaw_core::OperatorCommand {
        name: "duduclaw ops company-tools",
        path: &["ops", "company-tools"],
    }];

const AI_SESSION_REFUSAL: &str =
    "Company tools commands must be run from an operator terminal outside AI employee sessions.";

#[derive(Clone, Copy, ValueEnum, PartialEq, Eq)]
pub(crate) enum Mode {
    AdoptExact,
    UnifyFromAgent,
}

#[derive(Subcommand)]
pub(crate) enum CompanyToolsCommands {
    /// Review local MCP entries blocked by company policy.
    Scan {
        #[arg(long)]
        json: bool,
    },
    /// Adopt existing entries after explicit operator confirmation.
    Adopt {
        #[arg(long)]
        server: String,
        #[arg(
            long,
            value_delimiter = ',',
            conflicts_with = "all_matching",
            required_unless_present = "all_matching"
        )]
        agents: Vec<String>,
        #[arg(long)]
        all_matching: bool,
        #[arg(long, value_enum, default_value = "adopt-exact")]
        mode: Mode,
        #[arg(long)]
        source_agent: Option<String>,
        #[arg(long)]
        overwrite_divergent: bool,
        #[arg(long)]
        enable_if_disabled: bool,
        #[arg(long)]
        yes: bool,
    },
}

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

fn invalid(message: impl Into<String>) -> DuDuClawError {
    DuDuClawError::Gateway(message.into())
}

async fn call(socket: &mut Socket, method: &str, params: Value) -> Result<Value> {
    let id = uuid::Uuid::new_v4().to_string();
    let frame = WsFrame::Request {
        id: id.clone(),
        method: method.into(),
        params,
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        let request = serde_json::to_string(&frame).map_err(|_| invalid("Invalid company tools request."))?;
        socket.send(Message::Text(request.into())).await
            .map_err(|_| invalid("Could not send request to the local gateway."))?;
        while let Some(message) = socket.next().await {
            let message = message.map_err(|_| invalid("Local gateway connection ended."))?;
            if let Message::Text(text) = message
                && let Ok(WsFrame::Response { id: response_id, ok, payload, error }) = serde_json::from_str(&text)
                && response_id == id
            {
                return if ok {
                    payload.ok_or_else(|| invalid("Missing local gateway response."))
                } else if error.as_ref().and_then(Value::as_str) == Some("admin_required") {
                    Err(invalid("Current administrator access is required."))
                } else {
                    Err(invalid(format!("Local gateway rejected {method}. Check administrator access and the review parameters.")))
                };
            }
        }
        Err(invalid("Local gateway closed the connection."))
    }).await.map_err(|_| invalid("Local gateway request timed out."))?
}

async fn connect(home: &Path) -> Result<Socket> {
    // A dashboard access token also works when legacy gateway auth is disabled.
    let params = if let Some(jwt) = std::env::var("DUDUCLAW_ADMIN_JWT")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        json!({"jwt":jwt})
    } else {
        let env_token = std::env::var("DUDUCLAW_AUTH_TOKEN").ok();
        let token = crate::resolve_admin_auth_token(home, env_token.as_deref()).await
            .ok_or_else(|| invalid("Set DUDUCLAW_ADMIN_JWT to an administrator access token or configure gateway authentication."))?;
        json!({"token":token})
    };
    let (port, _) = duduclaw_core::gateway_port_for_home(home);
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(10),
        connect_async(format!("ws://127.0.0.1:{port}/ws")),
    )
    .await
    .map_err(|_| invalid("Local gateway connection timed out."))?
    .map_err(|_| invalid("Cannot connect to the local gateway."))?;
    let status = call(&mut socket, "connect", params).await?;
    if status["status"] != "authenticated" {
        return Err(invalid(
            "The local gateway did not authenticate the administrator.",
        ));
    }
    Ok(socket)
}

fn print_scan(result: &Value) {
    println!(
        "Registry: {}",
        result["registry_state"].as_str().unwrap_or("unavailable")
    );
    if let Some(groups) = result["groups"].as_array() {
        for group in groups {
            println!("{}", group["server"].as_str().unwrap_or("unknown"));
            for variant in group["variants"].as_array().into_iter().flatten() {
                let state = if variant["adoptable"] == true {
                    "adoptable"
                } else {
                    "blocked"
                };
                println!(
                    "  {} ({state})",
                    variant["variant_id"].as_str().unwrap_or("unknown")
                );
                for agent in variant["agents"].as_array().into_iter().flatten() {
                    println!(
                        "    {}: {}",
                        agent["agent_id"].as_str().unwrap_or("unknown"),
                        agent["reason"].as_str().unwrap_or("unknown")
                    );
                }
            }
        }
    }
    for file in result["unreadable_files"].as_array().into_iter().flatten() {
        println!(
            "{}: {}",
            file["agent_id"].as_str().unwrap_or("unknown"),
            file["reason"].as_str().unwrap_or("unreadable_file")
        );
    }
}

pub(crate) async fn run(home: &Path, command: CompanyToolsCommands) -> Result<()> {
    let mut markers = crate::ai_session_guard::command_markers();
    markers.extend(
        ["CODEX_THREAD_ID", "CLAUDECODE", "CLAUDE_CODE_SESSION_ID"]
            .into_iter()
            .filter(|key| crate::ai_session_guard::command_marker_is_present(key)),
    );
    if !markers.is_empty() {
        return Err(DuDuClawError::Config(AI_SESSION_REFUSAL.into()));
    }
    if matches!(&command, CompanyToolsCommands::Adopt { yes: false, .. }) {
        return Err(invalid(
            "Review the scan results and pass --yes to confirm adoption.",
        ));
    }
    let mut socket = connect(home).await?;
    match command {
        CompanyToolsCommands::Scan { json: output_json } => {
            let result = call(&mut socket, "company_tools.scan_unmanaged", json!({})).await?;
            if output_json {
                println!("{result:#}");
            } else {
                print_scan(&result);
            }
        }
        CompanyToolsCommands::Adopt {
            server,
            agents,
            all_matching,
            mode,
            source_agent,
            overwrite_divergent,
            enable_if_disabled,
            ..
        } => {
            if (mode == Mode::UnifyFromAgent) != source_agent.is_some() {
                return Err(invalid(
                    "--source-agent is required with --mode unify-from-agent.",
                ));
            }
            let result = call(
                &mut socket,
                "company_tools.scan_unmanaged",
                json!({"server":server}),
            )
            .await?;
            let mut candidates = BTreeMap::new();
            for group in result["groups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|g| g["kind"] == "stdio")
            {
                for variant in group["variants"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v["adoptable"] == true)
                {
                    for agent in variant["agents"].as_array().into_iter().flatten() {
                        if let (Some(id), Some(hash)) = (
                            agent["agent_id"].as_str(),
                            agent["raw_entry_sha256"].as_str(),
                        ) {
                            candidates.insert(id, hash);
                        }
                    }
                }
            }
            if !all_matching
                && agents
                    .iter()
                    .any(|agent| !candidates.contains_key(agent.as_str()))
            {
                return Err(invalid(
                    "A selected employee does not have a reviewable local MCP entry.",
                ));
            }
            let targets: Vec<_> = candidates
                .into_iter()
                .filter(|(id, _)| all_matching || agents.iter().any(|agent| agent.as_str() == *id))
                .map(|(id, hash)| json!({"agent_id":id,"raw_entry_sha256":hash}))
                .collect();
            if targets.is_empty() {
                return Err(invalid("No reviewable local MCP entries matched."));
            }
            let mode = match mode {
                Mode::AdoptExact => "adopt_exact",
                Mode::UnifyFromAgent => "unify_from_agent",
            };
            let response = call(&mut socket, "company_tools.adopt_batch", json!({
                "server":server,"confirmed":true,"mode":mode,"targets":targets,"source_agent_id":source_agent,
                "overwrite_divergent_confirmed":overwrite_divergent,"enable_if_disabled":enable_if_disabled
            })).await?;
            println!("{response:#}");
            if response["success"] != true
                || response["failed"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            {
                return Err(invalid("One or more employees could not be adopted."));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn scan_and_adopt_refuse_ai_sessions_before_authentication() {
        let home = tempfile::tempdir().unwrap();
        for key in [
            duduclaw_core::ENV_AGENT_ID,
            "CODEX_THREAD_ID",
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
        ] {
            let _session = crate::ai_session_guard::test_session(&[(key, "")]);
            for command in [
                CompanyToolsCommands::Scan { json: true },
                CompanyToolsCommands::Adopt {
                    server: "inventory".into(),
                    agents: Vec::new(),
                    all_matching: true,
                    mode: Mode::AdoptExact,
                    source_agent: None,
                    overwrite_divergent: false,
                    enable_if_disabled: false,
                    yes: true,
                },
            ] {
                assert!(
                    matches!(run(home.path(), command).await,
                    Err(DuDuClawError::Config(message)) if message == AI_SESSION_REFUSAL),
                    "{key}"
                );
            }
        }
    }
}
