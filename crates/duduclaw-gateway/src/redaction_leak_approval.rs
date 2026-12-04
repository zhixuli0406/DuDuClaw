//! Operator leak-test approval. Only the live gateway consumes approvals.
//!
//! Local request signatures authenticate the installation, not a human. The
//! authority is a dashboard decision by a still-active Admin, bound to the
//! exact request and consumed once through the shared operator-CLI gate.

use std::{net::SocketAddr, path::{Path, PathBuf}, sync::Arc, time::{Duration, Instant}};
use axum::{body::Bytes, extract::{ConnectInfo, DefaultBodyLimit, State}, http::{HeaderMap, StatusCode}, response::{IntoResponse, Response}, routing::post, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use crate::approval::{ApprovalBroker, ApprovalRecord, ApprovalStatus, operator_cli_gate as gate};
use crate::computer_use_sessions::auth::{check_peer, RateLimiter, ReplayGuard, NONCE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER};

pub const ACTION_KIND: &str = "redaction_leak_test";
const ROUTE: &str = "/api/internal/operator/redaction-leak-test";
const RESPONSE_DOMAIN: &str = "redaction-leak-test-response-v1";
const RESPONSE_SIGNATURE: &str = "x-duduclaw-leak-test-signature";
const LIMIT: usize = 4096;
const VALID_MINUTES: i64 = 5;
const TTL_SECS: i64 = 300;
const REFUSED: &str = "redaction leak-test 授權失敗；請確認 gateway 正在執行，並由管理員在儀表板核准完全相同的指令。";
pub const GO_TO_DASHBOARD: &str = "redaction leak-test 尚未執行：請到儀表板的待辦核准，由 Admin 核准後，在請求建立起 5 分鐘內重跑完全相同的指令；核准只能使用一次。";

pub const SPEC: gate::KindSpec = gate::KindSpec {
    kind: ACTION_KIND,
    validity: gate::Validity::Fixed(VALID_MINUTES),
    consume: gate::Consume::Once,
    reminders: false,
    max_pending_per_target: gate::DEFAULT_MAX_PENDING_PER_TARGET,
    max_pending_per_kind: gate::DEFAULT_MAX_PENDING_PER_KIND,
    push_cap_per_hour: Some(2),
    legacy_scope_key: "agent",
    admin_refusal: "資料遮蔽洩漏測試只能由管理員（Admin）在儀表板核准。",
    expired_text: "這筆資料遮蔽洩漏測試已逾期；請在終端機重新執行同一個指令。",
    channel_refusal: Some("資料遮蔽洩漏測試只能在儀表板由管理員決定。"),
    notice,
    on_push_suppressed: push_suppressed,
};

fn notice(_: &ApprovalRecord, _: bool, deadline: &str) -> String {
    format!("本機指令列要求執行資料遮蔽洩漏測試；系統無法確認下指令的人是誰。請由管理員在儀表板決定。期限：{deadline}")
}
fn push_suppressed(home: &Path, rec: &ApprovalRecord, pushed: usize) {
    duduclaw_security::audit::append_audit_event(home, &duduclaw_security::audit::AuditEvent::new(
        "redaction_leak_test_push_suppressed", gate::UNVERIFIED_ACTOR,
        duduclaw_security::audit::Severity::Warning,
        json!({"approval_id": rec.id.as_str(), "pushed_last_hour": pushed}),
    ));
}

/// Metadata only: never persist raw tool arguments, user text or output paths.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub agent: String,
    pub tool: String,
    pub arguments_digest: String,
    pub keep: bool,
}
impl Request {
    fn valid(&self) -> bool {
        duduclaw_core::is_valid_agent_id(&self.agent)
            && matches!(self.tool.as_str(), "db_select" | "db_query" | "csv_read" | "xlsx_read")
            && lower_hex(&self.arguments_digest, 64)
    }
    fn digest(&self) -> String {
        gate::digest(&[ACTION_KIND, &self.agent, &self.tool, &self.arguments_digest,
            if self.keep { "keep" } else { "discard" }])
    }
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
}

fn live_admin(home: &Path, decided_by: Option<&str>) -> bool {
    let Some(id) = decided_by.and_then(|v| v.strip_prefix("dashboard:")).filter(|v| !v.is_empty()) else { return false; };
    // No bootstrap/system fallback: a real, current Admin must exist.
    duduclaw_auth::UserDb::open_read_only(&home.join("users.db"))
        .and_then(|db| db.get_user(id))
        .is_ok_and(|user| user.is_some_and(|u| u.status == duduclaw_auth::UserStatus::Active
            && u.role == duduclaw_auth::UserRole::Admin))
}

async fn request_or_claim(home: &Path, broker: &ApprovalBroker, request: &Request, now: DateTime<Utc>) -> Result<gate::Gate, String> {
    if !request.valid() { return Err(REFUSED.into()); }
    // The shared gate checks decision age. Also enforce the request's absolute
    // expiry and the decider's current identity before considering any claim.
    for rec in broker.list_by_kind(ACTION_KIND).await? {
        if rec.status == ApprovalStatus::Approved
            && (rec.expires_at().is_none_or(|expiry| now >= expiry) || !live_admin(home, rec.decided_by.as_deref()))
        {
            broker.invalidate_request(&rec.id, "expired_or_admin_revoked").await?;
        }
    }
    let binding = gate::Binding {
        action: "leak-test", target: &request.agent, request_digest: request.digest(),
        state: "redaction-leak-test-v1".into(), state_policy: gate::StatePolicy::MustMatch, push_scope: None,
    };
    let summary = format!("資料遮蔽洩漏測試：員工 {}，工具 {}。將在隔離環境讀取部署資料並擷取一輪模型請求。參數摘要 {}。本機指令列身分未驗證；僅 Admin 可核准一次執行。",
        request.agent, request.tool, request.arguments_digest);
    let (result, _) = gate::gate(broker, &SPEC, &binding, gate::Filing {
        agent_id: &request.agent, summary: &summary, extra: json!({"agent": request.agent,
            "tool": request.tool, "arguments_digest": request.arguments_digest, "keep": request.keep}),
        ttl_secs: TTL_SECS,
    }, Some(VALID_MINUTES), now).await?;
    if let gate::Gate::Proceed(claim) = &result {
        // Fail closed if authority disappears while the approval is consumed.
        if !live_admin(home, Some(&claim.decided_by)) { return Err(REFUSED.into()); }
    }
    Ok(result)
}

struct RouteState { home: PathBuf, replay: ReplayGuard, rate: RateLimiter }
pub fn router(home: PathBuf) -> Router {
    Router::new().route(ROUTE, post(handle)).layer(DefaultBodyLimit::max(LIMIT))
        .with_state(Arc::new(RouteState { home, replay: ReplayGuard::default(), rate: RateLimiter::default() }))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request_digest: String,
    approval_id: String,
    decided_by: Option<String>,
    proceed: bool,
    expires_at: i64,
}

async fn handle(State(state): State<Arc<RouteState>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    let nonce = header(NONCE_HEADER);
    let timestamp = header(TIMESTAMP_HEADER);
    let now = Utc::now();
    let Some(key) = duduclaw_core::load_identity_key(&state.home) else { return StatusCode::UNAUTHORIZED.into_response(); };
    if check_peer(peer).is_err() || !lower_hex(nonce, 32)
        || !timestamp.parse::<i64>().is_ok_and(|t| now.timestamp().abs_diff(t) <= 30)
        || !duduclaw_core::verify_internal_request_signature(&key, ROUTE, "operator", timestamp, nonce, &body, header(SIGNATURE_HEADER))
    { return StatusCode::UNAUTHORIZED.into_response(); }
    if !state.rate.allow(ACTION_KIND, Instant::now()) || !state.replay.record(nonce, Instant::now()) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let Ok(request) = serde_json::from_slice::<Request>(&body) else { return StatusCode::BAD_REQUEST.into_response(); };
    let Ok(broker) = ApprovalBroker::open(&state.home) else { return StatusCode::SERVICE_UNAVAILABLE.into_response(); };
    let result = request_or_claim(&state.home, &broker, &request, now).await;
    let (approval_id, decided_by, proceed) = match result {
        Ok(gate::Gate::Proceed(claim)) => (claim.id.to_string(), Some(claim.decided_by), true),
        Ok(gate::Gate::Requested(id) | gate::Gate::Pending(id)) => (id.to_string(), None, false),
        _ => return StatusCode::FORBIDDEN.into_response(),
    };
    let reply = Reply { request_digest: request.digest(), approval_id, decided_by, proceed, expires_at: Utc::now().timestamp() + 15 };
    let Ok(bytes) = serde_json::to_vec(&reply) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response(); };
    let signature = duduclaw_core::internal_request_signature(&key, RESPONSE_DOMAIN, &request.digest(), timestamp, nonce, &bytes);
    ([("content-type", "application/json"), (RESPONSE_SIGNATURE, signature.as_str())], bytes).into_response()
}

/// First call files a card and refuses. After a dashboard approval, rerunning
/// exactly the same command consumes it in the live gateway and proceeds once.
pub async fn require_approval(home: &Path, request: &Request) -> Result<(), String> {
    let key = duduclaw_core::load_identity_key(home).ok_or(REFUSED)?;
    // Do not silently use a default endpoint when deployment config is broken.
    let config = std::fs::read_to_string(home.join("config.toml")).map_err(|_| REFUSED)?;
    let config = config.parse::<toml::Table>().map_err(|_| REFUSED)?;
    let gateway = match config.get("gateway") {
        Some(value) => Some(value.as_table().ok_or(REFUSED)?),
        None => None,
    };
    let configured = gateway.and_then(|g| g.get("port")).map(|value| {
        value.as_integer().and_then(|v| u16::try_from(v).ok()).filter(|v| *v != 0).ok_or(REFUSED)
    }).transpose()?;
    let port = match std::env::var("DUDUCLAW_PORT") {
        Ok(value) => value.parse::<u16>().ok().filter(|v| *v != 0).ok_or(REFUSED)?,
        Err(std::env::VarError::NotPresent) => configured.unwrap_or(duduclaw_core::DEFAULT_GATEWAY_PORT),
        Err(_) => return Err(REFUSED.into()),
    };
    exchange(port, &key, request).await
}

async fn exchange(port: u16, key: &[u8], request: &Request) -> Result<(), String> {
    if !request.valid() { return Err(REFUSED.into()); }
    let body = serde_json::to_vec(request).map_err(|_| REFUSED)?;
    if body.len() > LIMIT { return Err(REFUSED.into()); }
    let timestamp = Utc::now().timestamp().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let signature = duduclaw_core::internal_request_signature(key, ROUTE, "operator", &timestamp, &nonce, &body);
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5)).build().map_err(|_| REFUSED)?;
    let mut response = client.post(format!("http://127.0.0.1:{port}{ROUTE}"))
        .header("content-type", "application/json").header(TIMESTAMP_HEADER, &timestamp)
        .header(NONCE_HEADER, &nonce).header(SIGNATURE_HEADER, signature)
        .body(body).send().await.map_err(|_| REFUSED)?;
    if response.status() != StatusCode::OK { return Err(REFUSED.into()); }
    let signature = response.headers().get(RESPONSE_SIGNATURE).and_then(|v| v.to_str().ok()).ok_or(REFUSED)?.to_owned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| REFUSED)? {
        if bytes.len() + chunk.len() > LIMIT { return Err(REFUSED.into()); }
        bytes.extend_from_slice(&chunk);
    }
    verify_reply(key, request, &timestamp, &nonce, &bytes, &signature, Utc::now().timestamp())
}

fn verify_reply(key: &[u8], request: &Request, timestamp: &str, nonce: &str, bytes: &[u8], signature: &str, now: i64) -> Result<(), String> {
    if !duduclaw_core::verify_internal_request_signature(key, RESPONSE_DOMAIN, &request.digest(), timestamp, nonce, bytes, signature) {
        return Err(REFUSED.into());
    }
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| REFUSED)?;
    if reply.request_digest != request.digest() || reply.approval_id.is_empty()
        || reply.expires_at <= now || reply.expires_at > now + 15
    { return Err(REFUSED.into()); }
    if !reply.proceed { return Err(GO_TO_DASHBOARD.into()); }
    if !reply.decided_by.as_deref().is_some_and(|v| v.strip_prefix("dashboard:").is_some_and(|id| !id.is_empty())) {
        return Err(REFUSED.into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "redaction_leak_approval_tests.rs"]
mod tests;
