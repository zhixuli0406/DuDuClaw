//! Signed loopback admission for owner questions. A caller supplies only an
//! opaque turn id and question data; identity and provenance come from the host.
use std::{future::Future, net::SocketAddr, path::PathBuf, pin::Pin, sync::Arc, time::Instant};
use axum::{body::Bytes, extract::{ConnectInfo, DefaultBodyLimit, State}, http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response}, routing::post, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::computer_use_sessions::auth::{self, RateLimiter, ReplayGuard};

pub const ROUTE: &str = "/internal/owner-ask";
pub const RESPONSE_DOMAIN: &str = "owner-ask-response-v1";
pub const RESPONSE_HEADER: &str = "x-duduclaw-owner-ask-signature";
pub const MAX_BODY_BYTES: usize = 16 * 1024;
const REFUSED: &str = "這裡無法暫停詢問，請直接在回覆中提問。";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation { Eligible, Ask, Paused }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub op: Operation,
    pub turn_id: String,
    pub arguments: Option<AskArguments>,
}

/// Closed schema: no caller-provided owner, session, source or approval id.
/// Content validation, masking and wait bounds belong to the durable store.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskArguments {
    pub question: String,
    pub options: Vec<String>,
    pub default_option: usize,
    pub wait_mins: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind { Chat, Goal, Schedule }

/// Host-resolved context handed to persistence, never deserialized from a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedTurn {
    pub agent_id: String,
    pub turn_id: String,
    pub kind: Kind,
    pub ref_id: String,
    pub session_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub execution_source: Option<crate::execution_source::ExecutionSource>,
}

/// Persistence integration point. `available` must include configuration and
/// source admission; `ask` must repeat mutable gates and persist before success.
/// Production installs the durable store; initialization errors refuse asks.
pub trait Backend: Send + Sync {
    fn available(&self, context: &ResolvedTurn) -> bool;
    fn ask<'a>(&'a self, context: ResolvedTurn, arguments: AskArguments)
        -> Pin<Box<dyn Future<Output = Result<String, ()>> + Send + 'a>>;
}

struct RouteState {
    home: PathBuf,
    replay: ReplayGuard,
    rate: RateLimiter,
    backend: Option<Arc<dyn Backend>>,
}

pub fn router(home: PathBuf) -> Router {
    let backend = match super::store::Store::open(&home) {
        Ok(store) => Some(Arc::new(super::backend::DurableBackend::new(home.clone(), store)) as Arc<dyn Backend>),
        Err(error) => {
            tracing::warn!(%error, "owner ask store unavailable");
            None
        }
    };
    router_with_backend(home, backend)
}

pub fn router_with_backend(home: PathBuf, backend: Option<Arc<dyn Backend>>) -> Router {
    Router::new().route(ROUTE, post(handle))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(Arc::new(RouteState { home, backend,
            replay: ReplayGuard::default(), rate: RateLimiter::default() }))
}

async fn handle(State(state): State<Arc<RouteState>>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap, body: Bytes) -> Response {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_secs()).unwrap_or(0);
    let Ok(caller) = auth::authenticate(&state.home, peer, &headers, &body, now) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if duduclaw_core::is_reserved_agent_id(&caller.agent_id)
        || duduclaw_core::is_system_sender(&caller.agent_id)
        || !duduclaw_core::org_change::agent_exists(&state.home, &caller.agent_id)
        || std::fs::read_to_string(state.home.join("agents").join(&caller.agent_id).join("agent.toml"))
            .ok().and_then(|raw| toml::from_str::<toml::Value>(&raw).ok()).is_none()
    { return StatusCode::UNAUTHORIZED.into_response(); }
    if !state.rate.allow(&caller.agent_id, Instant::now())
        || !state.replay.record(&caller.nonce, Instant::now())
    { return StatusCode::UNAUTHORIZED.into_response(); }
    let Ok(request) = serde_json::from_slice::<Request>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if matches!(request.op, Operation::Ask) != request.arguments.is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Match the same still-valid key used for request verification, including
    // key rotation. Bind every semantic response to this nonce and employee.
    let Some(identity) = duduclaw_core::load_identity_key(&state.home) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(token) = duduclaw_core::current_agent_token(&state.home, &identity, &caller.agent_id) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let timestamp = headers.get(auth::TIMESTAMP_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    let signature = headers.get(auth::SIGNATURE_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    let Some(key) = crate::mcp_internal_key::valid_internal_keys(&state.home).into_iter().find(|key|
        duduclaw_core::verify_internal_request_signature(key.as_bytes(), &caller.agent_id, &token,
            timestamp, &caller.nonce, &body, signature)
    ) else { return StatusCode::UNAUTHORIZED.into_response(); };
    let value = execute(&state, &caller.agent_id, request).await;
    let Ok(bytes) = serde_json::to_vec(&value) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); };
    let signature = duduclaw_core::internal_request_signature(key.as_bytes(), &caller.agent_id, &token,
        RESPONSE_DOMAIN, &caller.nonce, &bytes);
    ([("content-type", "application/json"), (RESPONSE_HEADER, signature.as_str())], bytes).into_response()
}

pub(super) fn conversation_matches(session: &str, channel: &str, chat: &str) -> bool {
    if channel == "googlechat" {
        crate::googlechat_conversation::space_from_session(session) == Some(chat)
    } else {
        duduclaw_core::session_conversation(session) == format!("{channel}:{chat}")
    }
}

pub(super) fn resolve(agent: &str, turn: &str, snapshot: &crate::turn_context::OwnerAskTurn) -> Option<ResolvedTurn> {
    use duduclaw_knowledge::requester::{is_public_visitor_channel, RequesterIdentity};
    let mut context = ResolvedTurn { agent_id: agent.into(), turn_id: turn.into(), kind: Kind::Chat,
        ref_id: String::new(), session_id: snapshot.session_id.clone(), owner_user_id: None,
        execution_source: snapshot.execution.clone() };
    // Unknown execution kinds never fall back to chat, even with inherited
    // session/requester metadata. Autopilot cannot borrow a goal scope either.
    if let Some(source) = &snapshot.execution {
        if !matches!(source.kind.as_str(), "cron" | "assign_schedule") { return None; }
    }
    // A live group turn stays ineligible even if another host scope is nested.
    if let RequesterIdentity::ChannelUser { channel, chat, sender, attested_private, .. } = &snapshot.requester {
        if is_public_visitor_channel(channel) || sender.is_empty()
            || !(duduclaw_core::is_private_session(&format!("{channel}:{chat}"), sender) || *attested_private)
        { return None; }
    }
    if let Some(goal) = &snapshot.goal {
        context.kind = Kind::Goal;
        context.ref_id = goal.task_id.clone();
        context.owner_user_id = goal.owner_user_id.clone();
        return Some(context);
    }
    if let Some(source) = &snapshot.execution {
        context.kind = Kind::Schedule;
        context.ref_id = source.id.clone();
        context.owner_user_id = Some(source.owner_user_id.clone());
        return Some(context);
    }
    let session = snapshot.session_id.as_deref().filter(|s| !s.is_empty())?;
    let owner = match &snapshot.requester {
        RequesterIdentity::DashboardUser { user_id } => {
            let decision = snapshot.decision.as_ref()?;
            if decision.channel != "webchat" || decision.account_id != "gateway"
                || decision.principal_id != *user_id || decision.conversation_id != session
                || !crate::webchat::owns_webchat_session(session, &crate::webchat::webchat_owner_tag(user_id))
            { return None; }
            user_id
        }
        RequesterIdentity::ChannelUser { channel, chat, user_id: Some(user), .. } => {
            if !conversation_matches(session, channel, chat) { return None; }
            user
        }
        _ => return None,
    };
    duduclaw_core::HumanPrincipal::user(owner)?;
    context.ref_id = session.into();
    context.owner_user_id = Some(owner.clone());
    Some(context)
}

/// The host can ask the same backend without a subprocess/run credential.
/// This is only an inventory decision; dispatch still rechecks every gate.
#[cfg(target_os = "linux")]
pub(crate) fn eligible_for_guidance(home: &std::path::Path, agent: &str, turn: &str) -> bool {
    let Some(snapshot) = crate::turn_context::owner_ask_turn(agent, turn) else { return false; };
    if snapshot.paused || super::dispatch_barrier::attempted(home, agent, turn).unwrap_or(true) {
        return false;
    }
    let Some(context) = resolve(agent, turn, &snapshot) else { return false; };
    let Ok(store) = super::store::Store::existing(home) else { return false; };
    super::backend::DurableBackend::new(home.into(), store).available(&context)
}

fn refused() -> Value {
    // Unknown/unreadable/ended turns must stop dispatch, never report unpaused.
    json!({"ok":false,"eligible":false,"paused":true,"message":REFUSED})
}

async fn execute(state: &RouteState, agent: &str, request: Request) -> Value {
    let Some(snapshot) = crate::turn_context::owner_ask_turn(agent, &request.turn_id) else { return refused(); };
    if matches!(request.op, Operation::Paused) {
        return json!({"ok":true,"paused":snapshot.paused});
    }
    let Some(context) = resolve(agent, &request.turn_id, &snapshot) else { return refused(); };
    let available = !snapshot.paused && state.backend.as_ref().is_some_and(|backend| backend.available(&context));
    if matches!(request.op, Operation::Eligible) {
        return json!({"ok":true,"eligible":available,"paused":snapshot.paused,"kind":context.kind});
    }
    if !available { return refused(); }
    let (Some(backend), Some(arguments)) = (&state.backend, request.arguments) else { return refused(); };
    if !crate::turn_context::claim_owner_ask(agent, &request.turn_id, &snapshot) { return refused(); }
    match backend.ask(context, arguments).await {
        Ok(id) => json!({"ok":true,"id":id,"paused":true,"end_round":true}),
        Err(()) => refused(),
    }
}

#[cfg(test)]
mod tests;
