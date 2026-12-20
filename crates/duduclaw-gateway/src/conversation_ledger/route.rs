//! MCP sends execute here, so the gateway observes delivery before recording it.
//! No caller-supplied sender, session, notice kind or success assertion is accepted.
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Instant};
use axum::{body::Bytes, extract::{ConnectInfo, DefaultBodyLimit, State}, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::post, Router};
use duduclaw_agent::registry::AgentRegistry;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::RwLock;
use crate::computer_use_sessions::auth::{self, RateLimiter, ReplayGuard};

pub const ROUTE: &str = "/internal/outbound-notice";
pub const RESPONSE_DOMAIN: &str = "outbound-notice-response-v1";
pub const RESPONSE_HEADER: &str = "x-duduclaw-outbound-signature";
pub const MAX_BODY_BYTES: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub op: String,
    pub arguments: Value,
    pub turn_id: Option<String>,
    pub approval_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    channel: String,
    chat_id: String,
    text: String,
}

impl Message {
    fn parse(arguments: &Value) -> Result<Self, ()> {
        if !arguments.is_object() { return Err(()); }
        let message: Self = serde_json::from_value(arguments.clone()).map_err(|_| ())?;
        if message.channel.is_empty() || message.chat_id.is_empty() || message.text.is_empty()
            || message.channel != message.channel.trim() || message.chat_id != message.chat_id.trim()
        { return Err(()); }
        Ok(message)
    }
}

/// Apply the same closed argument schema before either transport, including
/// the MCP client's offline fallback. No notice metadata is caller-controlled.
pub fn valid_message_arguments(arguments: &Value) -> bool {
    Message::parse(arguments).is_ok()
}

/// A routed message must go through the gateway's current route checks.
pub fn message_requires_gateway(channel: &str) -> bool {
    crate::session::routed_takeover::is_routed_channel(channel)
}

mod routed;
pub(crate) use routed::{RECEIPT_DB, RECEIPT_DIRECTORY};

struct RouteState {
    reply: Option<Arc<crate::channel_reply::ReplyContext>>,
    home: PathBuf,
    registry: Arc<RwLock<AgentRegistry>>,
    replay: ReplayGuard,
    rate: RateLimiter,
    http: reqwest::Client,
}

pub fn router(home: PathBuf, registry: Arc<RwLock<AgentRegistry>>) -> Router {
    router_with_reply(home, registry, None)
}

pub(crate) fn router_with_reply(
    home: PathBuf, registry: Arc<RwLock<AgentRegistry>>,
    reply: Option<Arc<crate::channel_reply::ReplyContext>>,
) -> Router {
    Router::new().route(ROUTE, post(handle))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(Arc::new(RouteState { home, registry, reply, replay: ReplayGuard::default(),
            rate: RateLimiter::default(), http: reqwest::Client::new() }))
}

async fn handle(State(state): State<Arc<RouteState>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let Ok(caller) = auth::authenticate(&state.home, peer, &headers, &body, now) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Valid credentials alone do not establish a current employee identity.
    if duduclaw_core::is_reserved_agent_id(&caller.agent_id)
        || duduclaw_core::is_system_sender(&caller.agent_id)
        || !duduclaw_core::org_change::agent_exists(&state.home, &caller.agent_id)
        || std::fs::read_to_string(state.home.join("agents").join(&caller.agent_id).join("agent.toml")).is_err()
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.rate.allow(&caller.agent_id, Instant::now()) || !state.replay.record(&caller.nonce, Instant::now()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(request) = serde_json::from_slice::<Request>(&body) else { return StatusCode::BAD_REQUEST.into_response(); };
    // Bind the answer to this request too: a process squatting on the loopback
    // port cannot attest a successful send or a pre-dispatch refusal.
    let Some(identity) = duduclaw_core::load_identity_key(&state.home) else { return StatusCode::UNAUTHORIZED.into_response(); };
    let Some(token) = duduclaw_core::current_agent_token(&state.home, &identity, &caller.agent_id) else { return StatusCode::UNAUTHORIZED.into_response(); };
    let timestamp = headers.get(auth::TIMESTAMP_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    let signature = headers.get(auth::SIGNATURE_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    let Some(key) = crate::mcp_internal_key::valid_internal_keys(&state.home).into_iter().find(|key|
        duduclaw_core::verify_internal_request_signature(key.as_bytes(), &caller.agent_id, &token, timestamp, &caller.nonce, &body, signature)
    ) else { return StatusCode::UNAUTHORIZED.into_response(); };
    let (result, not_dispatched) = crate::egress_client::observe_builtin_dispatch(
        Box::pin(execute(&state, &caller.agent_id, &request))).await;
    let value = match result {
        Ok(()) => json!({"ok":true}),
        Err(()) => json!({"ok":false,"not_dispatched":not_dispatched,
            "message":"訊息未能確認送達；請確認員工權限、收件人核准與通道狀態。"}),
    };
    let Ok(bytes) = serde_json::to_vec(&value) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); };
    let signature = duduclaw_core::internal_request_signature(key.as_bytes(), &caller.agent_id, &token, RESPONSE_DOMAIN, &caller.nonce, &bytes);
    ([("content-type", "application/json"), (RESPONSE_HEADER, signature.as_str())], bytes).into_response()
}

/// Compare the whole destination tuple; a prefix or a different thread is not
/// the current conversation. Only the gateway's live turn registry supplies it.
fn current_conversation(agent: &str, turn: Option<&str>, channel: &str, chat: &str) -> bool {
    turn.and_then(|turn| crate::turn_context::reply_channel_for(agent, turn))
        .is_some_and(|reply| {
            let conversation = duduclaw_core::session_conversation(&reply);
            conversation == format!("{channel}:{chat}")
                || (channel == "discord" && conversation == format!("discord:thread:{chat}"))
                || (channel == "slack" && conversation == format!("slack:group:{chat}"))
        })
}

async fn message_access(
    home: &std::path::Path, agent: &str, turn: Option<&str>, channel: &str, chat: &str,
) -> Result<duduclaw_core::recipient_policy::Decision, ()> {
    use duduclaw_core::recipient_policy;
    let dir = crate::ephemeral::resolve_agent_dir(home, agent)
        .unwrap_or_else(|| home.join("agents").join(agent));
    // Lenient capability readers must never turn an unreadable file into a grant.
    {
        let raw = duduclaw_core::agent_toml::read_effective_text(&dir).map_err(|_| ())?;
        let config = toml::from_str::<toml::Value>(&raw).map_err(|_| ())?;
        if let Some(capabilities) = config.get("capabilities") {
            capabilities.clone().try_into::<duduclaw_core::types::CapabilitiesConfig>().map_err(|_| ())?;
        }
    }
    Box::pin(crate::computer_use_sessions::gates::tool_gates(home, agent, "send_message")).await.map_err(|_| ())?;
    let recipient = recipient_policy::channel_recipient(channel, chat).ok_or(())?;
    let policy = recipient_policy::load(home, Some(&dir));
    if !policy.valid { return Err(()); }
    let source = turn.and_then(|turn| crate::turn_context::source_conversation_for(agent, turn));
    let owners = crate::recipient_guard::owners(home, agent).map_err(|_| ())?;
    Ok(policy.evaluate(&[recipient], source.as_deref(), &owners))
}

async fn admit(state: &RouteState, agent: &str, request: &Request, message: &Message)
    -> Result<(crate::egress_client::SinkLease, Option<crate::approval::ApprovalRecord>), ()>
{
    use duduclaw_core::recipient_policy::Decision;
    use crate::approval::{ApprovalBroker, ApprovalId, action_grant::{
        ActionGrant, message_approval_for_review, verify_and_consume,
    }};
    let decision = message_access(&state.home, agent, request.turn_id.as_deref(),
        &message.channel, &message.chat_id).await?;
    let requires_gateway = message_requires_gateway(&message.channel);
    let mut approved = None;
    let mut reviewed = None;
    if let Some(id) = &request.approval_id {
        let broker = ApprovalBroker::open(&state.home).map_err(|_| ())?;
        let id = ApprovalId::from(id.clone());
        let grant = ActionGrant::build(agent, "send_message", &json!({"arguments":request.arguments}));
        if requires_gateway {
            use duduclaw_knowledge::requester::RequesterIdentity;
            let (session, requester) = if let Some(turn) = request.turn_id.as_deref() {
                let session = crate::turn_context::session_for(agent, turn).ok_or(())?;
                let requester = match crate::knowledge::turn_requesters::lookup(agent, turn).ok_or(())? {
                    RequesterIdentity::DashboardUser { user_id }
                    | RequesterIdentity::ChannelUser { user_id: Some(user_id), .. } => {
                        Some(duduclaw_core::HumanPrincipal::user(&user_id).ok_or(())?.to_string())
                    }
                    RequesterIdentity::System { on_behalf_of, .. } => on_behalf_of,
                    _ => return Err(()),
                };
                (Some(session), requester)
            } else {
                (None, None)
            };
            let origin = session.as_deref().zip(request.turn_id.as_deref());
            let row = Box::pin(message_approval_for_review(&broker, &id, &grant, origin, requester.as_deref()))
                .await.map_err(|_| ())?;
            approved = row.payload.get("egress_guard").cloned();
            reviewed = Some(row);
        } else {
            let row = Box::pin(broker.get(&id)).await.map_err(|_| ())?.ok_or(())?;
            approved = row.payload.get("egress_guard").cloned();
            drop(row);
            Box::pin(verify_and_consume(&broker, &id, &grant)).await.map_err(|_| ())?;
        }
    } else if crate::computer_use_sessions::gates::approval_required(&state.home, agent, "send_message") {
        return Err(());
    }
    if decision == Decision::Ask && approved.as_ref().and_then(|v| v.get("recipient_guard")).is_none() {
        return Err(());
    }
    let (lease, taint) = crate::egress_client::SinkLease::direct(
        &state.home, agent, request.turn_id.as_deref(), None).map_err(|_| ())?;
    crate::egress_gate::confirm_dispatch(&state.home, agent, "send_message", true,
        taint, approved.as_ref()).map_err(|_| ())?;
    Ok((lease, reviewed))
}

async fn execute(state: &RouteState, agent: &str, request: &Request) -> Result<(), ()> {
    crate::egress_client::builtin_not_dispatched();
    if request.op != "send_message" { return Err(()); }
    let message = Message::parse(&request.arguments)?;
    let (lease, reviewed) = Box::pin(admit(state, agent, request, &message)).await?;
    if message_requires_gateway(&message.channel) {
        if let ("googlechat", Some(reply), Some(reviewed)) =
            (message.channel.as_str(), state.reply.as_ref(), reviewed.as_ref())
        {
            match Box::pin(routed::send(reply, agent, request, &message, reviewed, lease)).await {
                routed::Outcome::Confirmed => return Ok(()),
                routed::Outcome::Uncertain => return Err(()),
                routed::Outcome::Review => {}
            }
        }
        crate::session::routed_takeover::hold_unverified_background(
            &state.home, "ledger.route", &message.channel, &message.chat_id,
            reviewed.as_ref().map_or("ledger", |row| row.id.as_str()),
        );
        return Err(());
    }
    let same = current_conversation(agent, request.turn_id.as_deref(), &message.channel, &message.chat_id);
    let sender = if same { request.turn_id.as_deref().and_then(|turn| crate::turn_context::reply_sender_for(agent, turn)) } else { None };
    // Resolve the app once. A Google Chat roster change while resolving the
    // landing must not send through one app and record in another app's bucket.
    let googlechat = if message.channel == "googlechat" {
        Some(Box::pin(crate::googlechat::PreparedNoticeText::prepare(
            &state.home, sender.as_deref(), &message.chat_id)).await.map_err(|_| ())?)
    } else { None };
    let owner = match googlechat.as_ref() {
        Some(prepared) => prepared.sender_agent().map(str::to_owned),
        None => Box::pin(super::delivery::sender_agent(&state.home, &message.channel,
            &message.chat_id, sender.as_deref(), None)).await,
    };
    let landing = if same { None } else {
        let registry = state.registry.read().await;
        Box::pin(super::resolve_landing(&state.home, &message.channel, &message.chat_id, None,
            owner.as_deref(), agent, Some(&registry))).await.ok()
    };
    lease.dispatched();
    let (result, not_dispatched) = crate::egress_client::observe_builtin_dispatch(
        Box::pin(super::delivery::record_delivery(&state.home, landing.as_ref(), &message.channel,
        crate::session_notice::NoticeKind::AgentMessage, "send_message", "", async {
            if let Some(prepared) = googlechat {
                Box::pin(prepared.send(&message.text)).await.map_err(|error| error.to_string())?;
            } else {
                Box::pin(crate::reminder_scheduler::send_channel_message_as(&state.home, &state.http,
                    &message.channel, &message.chat_id, &message.text, sender.as_deref())).await?;
            }
            Ok::<_, String>(message.text.clone())
        }))).await;
    if result.is_ok() {
        lease.terminal_response();
        crate::egress_client::builtin_dispatch_started();
    }
    else if not_dispatched {
        lease.not_dispatched();
        crate::egress_client::builtin_not_dispatched();
    } else {
        crate::egress_client::builtin_dispatch_started();
    }
    // Uncertain sends retain the sink fence until its normal expiry.
    result.map_err(|_| ())
}

#[cfg(test)]
mod tests;
