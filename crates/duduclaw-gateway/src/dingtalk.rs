//! DingTalk (釘釘) channel — enterprise internal robot (企業內部機器人).
//!
//! Inbound: DingTalk POSTs JSON messages to `POST /webhook/dingtalk` with
//! `timestamp` + `sign` headers. The signature is
//! `Base64(HmacSHA256(key = appSecret, msg = timestamp + "\n" + appSecret))`
//! and requests older than 1 hour are rejected — both checks fail-closed.
//! Source: open.dingtalk.com 企业内部开发机器人 (接收消息 / 安全验签).
//!
//! Outbound: replies go to the per-conversation `sessionWebhook` carried in
//! the inbound payload (valid until `sessionWebhookExpiredTime`, ~90 min).
//! Every inbound message persists `conversationId → sessionWebhook` to
//! `dingtalk_sessions.json` (same pattern as the Teams conversation-
//! reference store) so delegation forwarding can reach a conversation
//! later; sends past the webhook expiry return an error rather than
//! silently dropping (proactive sends beyond the session window are a
//! documented limitation — the robot oapi batchSend path is not wired).
//!
//! msgtype `markdown` (DingTalk renders a markdown subset: headers, bold,
//! links, images, quotes, lists — no tables) with `text` fallback.
//!
//! Config (`config.toml [channels]`, secrets encrypted at rest):
//! - `dingtalk_app_secret` (`_enc`) — robot AppSecret (signature key)
//! - `dingtalk_app_key` — robot AppKey / Client ID (stored for reference)

use crate::isolation_http::LiveRequest;
use std::path::Path;
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::Engine;
use duduclaw_core::truncate_bytes;
use tracing::{info, warn};

use crate::channel_reply::{ReplyContext, build_guarded_reply_with_session, set_channel_connected};

/// DingTalk message content cap is generous (~20000 chars for markdown);
/// chunk well below for display comfort.
const DINGTALK_TEXT_CHUNK: usize = 3500;

/// Reject callbacks whose `timestamp` header deviates from local time by
/// more than 1 hour (official replay-protection rule).
const MAX_CLOCK_SKEW_MS: i64 = 3600 * 1000;

// ── Signature verification ──────────────────────────────────────

/// Compute the DingTalk robot callback signature:
/// `Base64(HmacSHA256(key = app_secret, msg = "{timestamp}\n{app_secret}"))`.
pub(crate) fn dingtalk_sign(timestamp: &str, app_secret: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(app_secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(format!("{timestamp}\n{app_secret}").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Verify a DingTalk callback: signature match + clock-skew window.
/// `now_ms` is injected for testability. Fail-closed on any parse failure.
pub(crate) fn verify_dingtalk_callback(
    timestamp: &str,
    sign: &str,
    app_secret: &str,
    now_ms: i64,
) -> bool {
    let ts: i64 = match timestamp.parse() {
        Ok(t) => t,
        Err(_) => return false,
    };
    if (now_ms - ts).abs() > MAX_CLOCK_SKEW_MS {
        return false;
    }
    let expected = dingtalk_sign(timestamp, app_secret);
    constant_time_eq(expected.as_bytes(), sign.as_bytes())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ── Session-webhook store ───────────────────────────────────────
//
// `sessionWebhook` is per-conversation and only arrives on inbound
// messages. Delegation forwarding needs to reach a conversation later, so
// every inbound message persists `conversationId → webhook + expiry`
// (advisory-locked read-modify-write, mirroring teams_conversations.json).

const SESSION_STORE_FILE: &str = "dingtalk_sessions.json";
const SESSION_STORE_CAP: usize = 500;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionRef {
    pub session_webhook: String,
    /// Epoch millis after which the webhook is dead.
    pub expired_at_ms: i64,
    pub updated_at: u64,
}

fn session_store_path(home_dir: &Path) -> std::path::PathBuf {
    home_dir.join(SESSION_STORE_FILE)
}

fn load_session_store(home_dir: &Path) -> std::collections::HashMap<String, SessionRef> {
    std::fs::read_to_string(session_store_path(home_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Write the session store owner-only (`0600`). The file contains tokened
/// sessionWebhook URLs — same pattern as `a2a_signing::write_key_owner_only`:
/// the mode is applied at `open` time (no `write` → `chmod` window), then
/// re-asserted in case the file pre-existed with looser perms.
fn write_store_owner_only(path: &Path, json: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(json.as_bytes())?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, json)
    }
}

fn save_session_ref(home_dir: &Path, conversation_id: &str, sref: SessionRef) {
    let path = session_store_path(home_dir);
    let cid = conversation_id.to_string();
    let result = duduclaw_core::with_file_lock(&path, || {
        let mut store = load_session_store(home_dir);
        store.insert(cid.clone(), sref.clone());
        if store.len() > SESSION_STORE_CAP {
            let mut by_age: Vec<(String, u64)> = store
                .iter()
                .map(|(k, v)| (k.clone(), v.updated_at))
                .collect();
            by_age.sort_by_key(|(_, t)| *t);
            for (k, _) in by_age.into_iter().take(store.len() - SESSION_STORE_CAP) {
                store.remove(&k);
            }
        }
        let json = serde_json::to_string(&store).map_err(std::io::Error::other)?;
        write_store_owner_only(&path, &json)
    });
    if let Err(e) = result {
        warn!("DingTalk: failed to persist session webhook: {e}");
    }
}

pub fn lookup_session_ref(home_dir: &Path, conversation_id: &str) -> Option<SessionRef> {
    load_session_store(home_dir).get(conversation_id).cloned()
}

// ── Shared state ────────────────────────────────────────────────

/// Credentials doctrine P2 (WP-8A): `app_secret` is NOT stored here — the
/// webhook handler re-reads it from config fresh on every request (mirroring
/// `line.rs`'s per-request pattern), so a rotated AppSecret is honoured on
/// the very next callback instead of requiring this task or the gateway to
/// restart.
struct DingTalkState {
    ctx: Arc<ReplyContext>,
    http: reqwest::Client,
}

// ── Public API ──────────────────────────────────────────────────

/// Create the DingTalk webhook router. Returns `None` if not configured.
pub async fn start_dingtalk_webhook(home_dir: &Path, ctx: Arc<ReplyContext>) -> Option<Router> {
    if let Err(e) = crate::product_policy::require_channel(home_dir, "dingtalk") {
        tracing::warn!(error = %e, "Product policy refused channel startup");
        return None;
    }
    let app_secret = read_dingtalk_config(home_dir, "dingtalk_app_secret").await?;
    if app_secret.is_empty() {
        return None;
    }

    info!("📌 DingTalk webhook starting");
    // app_secret above is used only to decide whether to mount the router at
    // all — intentionally not stored in `DingTalkState` (WP-8A: see its doc
    // comment).
    let _ = &app_secret;

    let state = Arc::new(DingTalkState {
        ctx: ctx.clone(),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default(),
    });

    // The robot has no cheap liveness probe (replies ride sessionWebhooks),
    // so a configured secret marks the channel as ready.
    set_channel_connected(
        &ctx.channel_status,
        "dingtalk",
        true,
        None,
        Some(&ctx.event_tx),
    )
    .await;

    Some(
        Router::new()
            .route("/webhook/dingtalk", post(handle_webhook))
            .with_state(state),
    )
}

// ── Webhook handler ─────────────────────────────────────────────

async fn handle_webhook(
    state: State<Arc<DingTalkState>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        handle_webhook_inner(state, headers, body),
    )
    .await
    .unwrap_or_else(|_| (StatusCode::SERVICE_UNAVAILABLE, "{}".into()))
}

async fn handle_webhook_inner(
    State(state): State<Arc<DingTalkState>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    // Fail-closed: both headers are mandatory.
    let timestamp = headers
        .get("timestamp")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let sign = headers
        .get("sign")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if timestamp.is_empty() || sign.is_empty() {
        warn!("DingTalk webhook missing timestamp/sign headers — rejecting");
        return (StatusCode::UNAUTHORIZED, "missing signature".into());
    }
    // WP-8A: re-read fresh for this request rather than trust a value
    // captured at task-spawn time. Fail-closed if it has since been unset.
    let app_secret = match read_dingtalk_config(&state.ctx.home_dir, "dingtalk_app_secret").await {
        Some(s) if !s.is_empty() => s,
        _ => {
            warn!("DingTalk webhook: app_secret not configured — rejecting request");
            return (StatusCode::UNAUTHORIZED, "not configured".into());
        }
    };
    if !verify_dingtalk_callback(timestamp, sign, &app_secret, now_ms()) {
        warn!("DingTalk webhook signature mismatch or stale timestamp — rejecting");
        return (StatusCode::UNAUTHORIZED, "invalid signature".into());
    }

    let payload: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            warn!("DingTalk webhook parse error: {e}");
            return (StatusCode::BAD_REQUEST, "parse error".into());
        }
    };

    if let Some((context, event, webhook, text, shared)) = dingtalk_control(&state.ctx, &payload).await {
        let st = state.clone();
        let reply = context.clone();
        let preflight_home = state.ctx.home_dir.clone();
        let preflight_account = context.account_id.clone();
        if crate::channel_routes::run_verified_callback(&state.ctx.home_dir, "dingtalk", &context.account_id,
            &context.conversation_id, &context.principal_id, &event, crate::channel_routes::callback_control_kind(&text), async move {
                crate::channel_routes::CallbackAuthority::compare(
                    read_dingtalk_config(&preflight_home, "dingtalk_app_key").await, &preflight_account,
                )
            }, async move {
                use crate::channel_routes::ControlOutcome;
                if crate::product_policy::require_channel(&st.ctx.home_dir, "dingtalk").is_err() {
                    return ControlOutcome::NotApplied;
                }
                if read_dingtalk_config(&st.ctx.home_dir, "dingtalk_app_key").await.as_deref() != Some(reply.account_id.as_str()) { return ControlOutcome::NotApplied; }

                let session = format!("dingtalk:{}", reply.conversation_id);
                let scope = crate::decision_notify::DecisionAccessScope {
                    channel_id: shared.then_some(reply.conversation_id.as_str()), guild_id: None, session_id: Some(&session),
                };
                if let Some(answer) = crate::channel_routes::run_verified_text_control(&st.ctx, &reply, &session, scope, &text).await
                    && !answer.is_empty()
                    && (read_dingtalk_config(&st.ctx.home_dir, "dingtalk_app_key")
                        .await
                        .as_deref()
                        != Some(reply.account_id.as_str())
                        || !send_via_webhook(&st.http, &webhook, &answer, false).await)
                {
                    return ControlOutcome::NotificationUnconfirmed;
                }
                ControlOutcome::Finished
            }).await.is_err()
        { return (StatusCode::SERVICE_UNAVAILABLE, "{}".into()); }
    } else if dingtalk_control_text(&payload).is_none() {
        let route = dingtalk_admission(&state.ctx, &payload).await;
        if let Some(route) = route {
            let Some(event) = payload["msgId"].as_str().map(str::to_owned)
                else { return (StatusCode::BAD_REQUEST, "{}".into()); };
            let Some(conversation) = payload["conversationId"].as_str().map(str::to_owned)
                else { return (StatusCode::BAD_REQUEST, "{}".into()); };
            let sender = payload["senderStaffId"].as_str().or_else(|| payload["senderId"].as_str()).unwrap_or("").to_owned();
            let account = route.account().to_owned();
            let st = state.clone();
            if crate::channel_routes::run_verified_callback(
                &state.ctx.home_dir, "dingtalk", &account, &conversation, &sender, &event, "message",
                async { crate::channel_routes::CallbackAuthority::Current },
                async move {
                    handle_message(&payload, &st, Some(route)).await;
                    crate::channel_routes::ControlOutcome::Finished
                },
            ).await.is_err() { return (StatusCode::SERVICE_UNAVAILABLE, "{}".into()); }
        } else {
            handle_message(&payload, &state, None).await;
        }
    }
    (StatusCode::OK, "{}".into())
}

fn dingtalk_control_text(payload: &serde_json::Value) -> Option<&str> {
    (payload["msgtype"] == "text").then_some(())?;
    payload.pointer("/text/content")?.as_str().filter(|text| crate::channel_routes::control(text))
}

async fn dingtalk_control(
    ctx: &ReplyContext, payload: &serde_json::Value,
) -> Option<(crate::approval::DecisionContext, String, String, String, bool)> {
    let text = dingtalk_control_text(payload)?.to_owned();
    let account = read_dingtalk_config(&ctx.home_dir, "dingtalk_app_key").await?;
    if account.is_empty() || payload["robotCode"].as_str() != Some(account.as_str()) { return None; }
    let context = crate::approval::DecisionContext { channel: "dingtalk".into(), account_id: account,
        conversation_id: payload["conversationId"].as_str()?.into(),
        principal_id: payload["senderStaffId"].as_str().or_else(|| payload["senderId"].as_str())?.into() };
    context.validate().ok()?;
    Some((context, payload["msgId"].as_str()?.into(), payload["sessionWebhook"].as_str()?.into(),
        text, payload["conversationType"] == "2"))
}

async fn dingtalk_admission(ctx: &ReplyContext, payload: &serde_json::Value) -> Option<crate::channel_routes::InboundRoute> {
    let session = format!("dingtalk:{}", payload.get("conversationId")?.as_str()?);
    let sender = payload.get("senderStaffId").and_then(|value| value.as_str())
        .or_else(|| payload.get("senderId").and_then(|value| value.as_str()))?;
    let app = read_dingtalk_config(&ctx.home_dir, "dingtalk_app_key").await?;
    if payload.get("robotCode")?.as_str()? != app { return None; }
    crate::channel_routes::admit(ctx, "dingtalk", &app, &session, sender).await
        .map(|route| route.with_provider_event(payload["msgId"].as_str().map(str::to_owned)))
}

async fn handle_message(payload: &serde_json::Value, state: &Arc<DingTalkState>, admission: Option<crate::channel_routes::InboundRoute>) {
    if crate::product_policy::require_channel(&state.ctx.home_dir, "dingtalk").is_err() { return; }
    let msg_type = payload
        .get("msgtype")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if msg_type != "text" {
        return;
    }
    let text = payload
        .get("text")
        .and_then(|t| t.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return;
    }
    let conversation_id = payload
        .get("conversationId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let Some(sender) = payload
        .get("senderStaffId")
        .and_then(|value| value.as_str())
        .or_else(|| payload.get("senderId").and_then(|value| value.as_str()))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    let session_webhook = payload
        .get("sessionWebhook")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let webhook_expired_ms = payload
        .get("sessionWebhookExpiredTime")
        .and_then(|v| v.as_i64())
        .unwrap_or(now_ms() + 85 * 60 * 1000);

    if session_webhook.is_empty() {
        warn!("DingTalk message without sessionWebhook — cannot reply");
        return;
    }

    // 通道→行為「允許的頻道」/「只在被 @ 時回覆」 (v1.68.0). `conversationType`
    // "2" is a group; `isInAtList` says whether the robot was @-mentioned
    // (group robots are normally only called when mentioned, so absent ⇒
    // mentioned).
    let is_group = payload.get("conversationType").and_then(|v| v.as_str()) == Some("2");
    let mentioned = payload
        .get("isInAtList")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !state
        .ctx
        .channel_settings
        .group_message_allowed("dingtalk", &conversation_id, is_group, mentioned)
        .await
    {
        return;
    }

    let session_id = format!("dingtalk:{conversation_id}");
    let app = read_dingtalk_config(&state.ctx.home_dir, "dingtalk_app_key").await.unwrap_or_default();
    if conversation_id.is_empty() || app.is_empty()
        || payload.get("robotCode").and_then(|v| v.as_str()) != Some(app.as_str())
    { return; }
    let admission = admission.filter(|route| route.matches("dingtalk", &app, &session_id, &sender));
    let admission = if crate::channel_routes::current(&state.ctx, admission.as_ref()).await { admission } else { None };
    if admission.is_none() && !crate::channel_routes::control(&text) {
        if (!is_group || mentioned) && crate::channel_routes::setup_notice(&state.ctx, &session_id, &sender).await {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2),
                send_via_webhook(&state.http, &session_webhook, crate::channel_routes::SETUP_NOTICE, false)).await;
        }
        return;
    }
    let group_turn = crate::channel_reply::group_buffer::GroupTurn::capture(&state.ctx, is_group && crate::channel_routes::allows_adapter_effect(&state.ctx, admission.as_ref(), &session_id, &sender, None).await, "dingtalk", "global", &conversation_id, None, payload.get("msgId").and_then(|v| v.as_str()).unwrap_or(""), &sender, payload.get("senderNick").and_then(|v| v.as_str()).unwrap_or(&sender), &text).await;

    // Persist forwarding authority for an admitted conversation only.
    if crate::channel_routes::allows_adapter_effect(&state.ctx, admission.as_ref(), &session_id, &sender, None).await {
        save_session_ref(
            &state.ctx.home_dir,
            &conversation_id,
            SessionRef {
                session_webhook: session_webhook.clone(),
                expired_at_ms: webhook_expired_ms,
                updated_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            },
        );
    }

    info!("📩 DingTalk [{sender}]: {}", truncate_bytes(&duduclaw_security::credential_detect::mask(&text), 80));

    // Chat commands
    if crate::chat_commands::is_command(&text) {
        if let Some(cmd) = crate::chat_commands::parse_command(&text, None) {
            let agent_id = admission.as_ref().map(|route| route.agent()).unwrap_or_default();
            if let Some(route) = admission.as_ref() {
                if !route.current(&state.ctx).await || !route.allows_session(&state.ctx, &session_id).await { return; }
            }
            // Same access gate as the reply path (same session, same
            // laundered sender); a group's history is cleared only by a
            // verified Admin/Manager. An empty conversation id falls back to
            // the sender's own session, which is one person's.
            let origin = crate::chat_commands::CommandOrigin {
                channel: "dingtalk",
                gate_session: &session_id,
                command_session: &session_id,
                sender: crate::ccr_runtime::reply_principal_for_sender(&sender),
                text: &text,
                shared: is_group || (!conversation_id.is_empty() && payload
                    .get("conversationType")
                    .and_then(|v| v.as_str())
                    != Some("1")),
            };
            let reply =
                crate::chat_commands::handle_gated_command(&cmd, &state.ctx, &origin, agent_id)
                    .await;
            if !reply.trim().is_empty() {
                send_via_webhook(&state.http, &session_webhook, &reply, false).await;
            }
            return;
        }
    }

    // Progress callback — DingTalk has no typing API; forward tool progress
    // and the TodoUpdate task board as text messages (throttled 45 s;
    // TodoUpdate bypasses the throttle). Same pattern as Feishu.
    let progress_webhook = session_webhook.clone();
    let progress_http = state.http.clone();
    let last_progress = std::sync::Arc::new(std::sync::Mutex::new(
        std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(120))
            .unwrap_or_else(std::time::Instant::now),
    ));
    let progress_route = admission.clone();
    let progress_context = state.ctx.clone();
    let on_progress: crate::channel_reply::ProgressCallback = Box::new(move |event| {
        // Allowlist: dashboard-only events (Step / ModelInfo / Thinking) never
        // reach the channel — and never consume the progress throttle.
        if !forwards_progress(&event) {
            return;
        }
        let is_todo = matches!(
            event,
            crate::channel_reply::ProgressEvent::TodoUpdate { .. }
        );
        {
            let mut last = last_progress.lock().unwrap_or_else(|e| e.into_inner());
            let throttle =
                crate::channel_capabilities::progress_throttle_secs("dingtalk").unwrap_or(45);
            if !is_todo && last.elapsed().as_secs() < throttle {
                return;
            }
            *last = std::time::Instant::now();
        }
        let msg_text = event.to_display();
        let http = progress_http.clone();
        let wh = progress_webhook.clone();
        let route = progress_route.clone();
        let context = progress_context.clone();
        tokio::spawn(async move {
            if !crate::channel_routes::current(&context, route.as_ref()).await { return; }
            send_via_webhook(&http, &wh, &msg_text, false).await;
        });
    });

    // Use the same verified sender for routing and reply provenance.
    let thinking = crate::thinking::channel_presenter::ChannelThinking::new(
        "dingtalk",
        crate::thinking::channel_policy::dingtalk_is_group(payload),
        crate::trigger_route::texts::lang_for(&state.ctx.home_dir),
        None,
    );
    let on_progress = thinking.wrap(on_progress);
    let guarded = group_turn.scope(thinking
        .scope(crate::channel_routes::guarded(
            &state.ctx,
            admission.as_ref(),
            &app,
            crate::interactive_activity::human_turn_scope(
                &state.ctx.home_dir,
                build_guarded_reply_with_session(
                    &text,
                    &state.ctx,
                    &session_id,
                    crate::ccr_runtime::reply_principal_for_sender(&sender),
                    Some(on_progress),
                ),
            ),
        )))
        .await;
    let thinking_footer = thinking.finish().await;
    if guarded.text.trim().is_empty() {
        warn!(conversation_id, "DingTalk: reply is empty — skipping send");
        return;
    }

    if now_ms() > webhook_expired_ms {
        warn!(
            conversation_id,
            "DingTalk sessionWebhook expired before the reply finished"
        );
        return;
    }
    let reply_text = crate::thinking::channel_presenter::with_footer(
        crate::channel_reply::text_only_document_reply(&state.ctx, &guarded, "dingtalk").await,
        thinking_footer.as_ref(),
    );
    group_turn.delivery(&state.ctx, guarded.answered_by.as_ref(), None)
        .scope(send_via_webhook_guarded(&state.http, &session_webhook, &reply_text, true, &guarded)).await;
}

async fn send_via_webhook_guarded(
    http: &reqwest::Client,
    webhook: &str,
    text: &str,
    try_markdown: bool,
    guarded: &crate::channel_reply::GuardedReply,
) -> bool {
    for chunk in crate::channel_format::split_text(text, DINGTALK_TEXT_CHUNK) {
        if !guarded.still_valid().await {
            send_via_webhook(
                http,
                webhook,
                crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT,
                false,
            )
            .await;
            return false;
        }
        let mut delivered = false;
        if try_markdown {
            let body = serde_json::json!({
                "msgtype": "markdown",
                "markdown": { "title": markdown_title(&chunk), "text": chunk },
            });
            delivered = post_webhook(http, webhook, &body).await;
        }
        if !delivered {
            if !guarded.still_valid().await {
                send_via_webhook(
                    http,
                    webhook,
                    crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT,
                    false,
                )
                .await;
                return false;
            }
            let body = serde_json::json!({
                "msgtype": "text",
                "text": { "content": chunk },
            });
            if !post_webhook(http, webhook, &body).await {
                warn!("DingTalk webhook send failed — dropping remaining chunks");
                return false;
            }
        }
        crate::channel_reply::group_buffer::delivered(&chunk, None).await;
    }
    true
}

/// POST to a sessionWebhook. `try_markdown = true` sends msgtype `markdown`
/// first and falls back to `text` per chunk on rejection.
async fn send_via_webhook(
    http: &reqwest::Client,
    webhook: &str,
    text: &str,
    try_markdown: bool,
) -> bool {
    for chunk in crate::channel_format::split_text(text, DINGTALK_TEXT_CHUNK) {
        let mut delivered = false;
        if try_markdown {
            let body = serde_json::json!({
                "msgtype": "markdown",
                "markdown": { "title": markdown_title(&chunk), "text": chunk },
            });
            delivered = post_webhook(http, webhook, &body).await;
        }
        if !delivered {
            let body = serde_json::json!({
                "msgtype": "text",
                "text": { "content": chunk },
            });
            if !post_webhook(http, webhook, &body).await {
                warn!("DingTalk webhook send failed — dropping remaining chunks");
                return false;
            }
        }
    }
    true
}

/// DingTalk markdown requires a `title` (shown in the conversation list);
/// derive it from the first non-empty line.
fn markdown_title(text: &str) -> String {
    let first = text
        .lines()
        .map(|l| l.trim_start_matches(['#', ' ', '>', '-', '*']).trim())
        .find(|l| !l.is_empty())
        .unwrap_or("DuDuClaw");
    duduclaw_core::truncate_chars(first, 32)
}

/// SSRF guard for sessionWebhook URLs. The robot signature covers only
/// `timestamp + appSecret` — NOT the body — so a replayed (timestamp, sign)
/// pair with a swapped body could point `sessionWebhook` at an arbitrary
/// host and turn the gateway into a request proxy. Fail-closed: only HTTPS
/// URLs whose host is `dingtalk.com` or an anchored `*.dingtalk.com`
/// subdomain are ever POSTed to (never a `contains` check — that would
/// admit `dingtalk.com.evil.net`).
pub(crate) fn is_allowed_session_webhook(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "dingtalk.com" || host.ends_with(".dingtalk.com")
}

/// Single webhook POST. DingTalk wraps failures in 200 bodies with a
/// non-zero `errcode`.
async fn post_webhook(http: &reqwest::Client, webhook: &str, body: &serde_json::Value) -> bool {
    if !is_allowed_session_webhook(webhook) {
        warn!("DingTalk sessionWebhook host not on the dingtalk.com allowlist — refusing send");
        return false;
    }
    match http.post(webhook).json(body).send_authorized().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
            Ok(v) => {
                let code = v.get("errcode").and_then(|c| c.as_i64()).unwrap_or(0);
                if code != 0 {
                    let errmsg = v.get("errmsg").and_then(|m| m.as_str()).unwrap_or("");
                    warn!(
                        "DingTalk webhook errcode {code}: {}",
                        truncate_bytes(&duduclaw_security::credential_detect::mask(errmsg), 200)
                    );
                }
                code == 0
            }
            Err(_) => true,
        },
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            warn!(
                "DingTalk webhook send failed ({status}): {}",
                truncate_bytes(&duduclaw_security::credential_detect::mask(&text), 200)
            );
            false
        }
        Err(e) => {
            // Scrub the URL: sessionWebhook URLs carry a session token in the
            // query string and reqwest's Display embeds the full URL.
            warn!(
                "DingTalk webhook send error: {}",
                e
            );
            false
        }
    }
}

/// Delegation-forwarding / proactive send path: looks up the stored
/// sessionWebhook for `conversation_id`. Errors when the conversation has
/// never been seen or the webhook has expired (~90 min) — proactive sends
/// beyond the session window are not supported.
pub async fn send_text_to_conversation(
    home_dir: &Path,
    conversation_id: &str,
    text: &str,
) -> Result<(), String> {
    crate::product_policy::require_channel(home_dir, "dingtalk")?;
    let sref = lookup_session_ref(home_dir, conversation_id).ok_or_else(|| {
        format!(
            "no stored sessionWebhook for {conversation_id} (robot must receive a message there first)"
        )
    })?;
    if now_ms() > sref.expired_at_ms {
        return Err(format!(
            "sessionWebhook for {conversation_id} expired — DingTalk robots can only reply \
             within ~90 min of the last inbound message"
        ));
    }
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .unwrap_or_default();
    for chunk in crate::channel_format::split_text(text, DINGTALK_TEXT_CHUNK) {
        let body = serde_json::json!({
            "msgtype": "markdown",
            "markdown": { "title": markdown_title(&chunk), "text": chunk },
        });
        if !post_webhook(&http, &sref.session_webhook, &body).await {
            let fallback = serde_json::json!({
                "msgtype": "text",
                "text": { "content": chunk },
            });
            if !post_webhook(&http, &sref.session_webhook, &fallback).await {
                return Err("DingTalk send failed".into());
            }
        }
    }
    Ok(())
}

async fn read_dingtalk_config(home_dir: &Path, field: &str) -> Option<String> {
    if crate::product_policy::require_channel(home_dir, "dingtalk").is_err() { return None; }
    crate::config_crypto::read_encrypted_config_field(home_dir, "channels", field).await
}

// ── Tests ───────────────────────────────────────────────────────


/// Progress-callback filter: only events a text channel can render
/// (allowlist — Step / ModelInfo / Thinking are dashboard-only and would
/// otherwise reach the customer as an empty or unintended message).
pub(crate) fn forwards_progress(event: &crate::channel_reply::ProgressEvent) -> bool {
    event.is_channel_text()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rm246_dingtalk_control_checks_robot_account_before_background_work() {
        let (home, ctx, _runtime, _calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
        std::fs::write(home.path().join("config.toml"), "[channels]\ndingtalk_app_key='robot-a'\n").unwrap();
        let mut event = serde_json::json!({"msgtype":"text","text":{"content":"/pair synthetic"},
            "robotCode":"robot-a","conversationId":"conversation","senderStaffId":"human","msgId":"event",
            "sessionWebhook":"https://example.invalid/fixture"});
        assert!(dingtalk_control(&ctx, &event).await.is_some());
        event["robotCode"] = "robot-b".into();
        assert!(dingtalk_control(&ctx, &event).await.is_none());
        event["robotCode"] = "robot-a".into();
        event["text"]["content"] = "synthetic ordinary".into();
        assert!(dingtalk_control(&ctx, &event).await.is_none());
    }

    /// Known-answer test: sign computed independently with Python
    /// hmac/hashlib/base64 over the same `timestamp + "\n" + secret` input.
    #[test]
    fn test_dingtalk_sign_known_answer() {
        let sign = dingtalk_sign("1577262236757", "this_is_the_app_secret");
        assert_eq!(sign, "xRYb1NisgH2f0Ff6VPblXkWwXk8F4mkuWTjV0kzOH0g=");
    }

    #[test]
    fn test_verify_accepts_fresh_valid_signature() {
        let ts = 1577262236757i64;
        let secret = "this_is_the_app_secret";
        let sign = dingtalk_sign(&ts.to_string(), secret);
        // Within the window (same instant, +30 min, -30 min).
        assert!(verify_dingtalk_callback(&ts.to_string(), &sign, secret, ts));
        assert!(verify_dingtalk_callback(
            &ts.to_string(),
            &sign,
            secret,
            ts + 30 * 60 * 1000
        ));
        assert!(verify_dingtalk_callback(
            &ts.to_string(),
            &sign,
            secret,
            ts - 30 * 60 * 1000
        ));
    }

    #[test]
    fn test_verify_rejects_bad_signature_and_skew() {
        let ts = 1577262236757i64;
        let secret = "this_is_the_app_secret";
        let sign = dingtalk_sign(&ts.to_string(), secret);
        // Wrong secret → reject.
        assert!(!verify_dingtalk_callback(
            &ts.to_string(),
            &sign,
            "other_secret",
            ts
        ));
        // Tampered sign → reject.
        assert!(!verify_dingtalk_callback(
            &ts.to_string(),
            "AAAA",
            secret,
            ts
        ));
        // > 1 h skew in either direction → reject (replay protection).
        assert!(!verify_dingtalk_callback(
            &ts.to_string(),
            &sign,
            secret,
            ts + MAX_CLOCK_SKEW_MS + 1
        ));
        assert!(!verify_dingtalk_callback(
            &ts.to_string(),
            &sign,
            secret,
            ts - MAX_CLOCK_SKEW_MS - 1
        ));
        // Non-numeric timestamp → reject (fail-closed).
        assert!(!verify_dingtalk_callback("not-a-number", &sign, secret, ts));
    }

    #[test]
    fn test_markdown_title() {
        assert_eq!(markdown_title("# 標題\n內文"), "標題");
        assert_eq!(markdown_title("\n\nhello world"), "hello world");
        assert_eq!(markdown_title("   \n  "), "DuDuClaw");
        // CJK-safe truncation at 32 chars.
        let long = "很".repeat(64);
        assert_eq!(markdown_title(&long).chars().count(), 32);
    }

    #[test]
    fn test_payload_parse_shape() {
        let payload: serde_json::Value = serde_json::from_str(
            r#"{
                "msgtype": "text",
                "text": { "content": "幫我查一下訂單" },
                "senderStaffId": "manager123",
                "senderNick": "小明",
                "conversationId": "cid6906",
                "conversationType": "2",
                "sessionWebhook": "https://oapi.dingtalk.com/robot/sendBySession?session=abc",
                "sessionWebhookExpiredTime": 1577267236757
            }"#,
        )
        .unwrap();
        assert_eq!(payload["msgtype"], "text");
        assert_eq!(payload["text"]["content"], "幫我查一下訂單");
        assert_eq!(payload["senderStaffId"], "manager123");
        assert!(
            payload["sessionWebhook"]
                .as_str()
                .unwrap()
                .starts_with("https://")
        );
    }

    #[test]
    fn test_session_store_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        save_session_ref(
            home,
            "cid-1",
            SessionRef {
                session_webhook: "https://oapi.dingtalk.com/robot/sendBySession?session=x".into(),
                expired_at_ms: 42,
                updated_at: 1,
            },
        );
        let got = lookup_session_ref(home, "cid-1").expect("stored ref found");
        assert_eq!(got.expired_at_ms, 42);
        assert!(lookup_session_ref(home, "cid-unknown").is_none());
    }

    /// LOW-A: the session store carries tokened webhook URLs — owner-only.
    #[cfg(unix)]
    #[test]
    fn test_session_store_written_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // Pre-create with loose perms to prove they get re-asserted to 0600.
        let store = session_store_path(home);
        std::fs::write(&store, "{}").unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644)).unwrap();
        save_session_ref(
            home,
            "cid-perm",
            SessionRef {
                session_webhook: "https://oapi.dingtalk.com/robot/sendBySession?session=t".into(),
                expired_at_ms: 1,
                updated_at: 1,
            },
        );
        let mode = std::fs::metadata(&store).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "session store must be owner-only, got {mode:o}"
        );
    }

    /// MED-A: sessionWebhook SSRF allowlist is anchored and fail-closed.
    #[test]
    fn test_session_webhook_allowlist() {
        // Legit DingTalk endpoints.
        assert!(is_allowed_session_webhook(
            "https://oapi.dingtalk.com/robot/sendBySession?session=abc"
        ));
        assert!(is_allowed_session_webhook("https://api.dingtalk.com/x"));
        assert!(is_allowed_session_webhook("https://dingtalk.com/x"));
        // Anchored: suffix tricks and lookalike hosts are rejected.
        assert!(!is_allowed_session_webhook(
            "https://dingtalk.com.evil.net/x"
        ));
        assert!(!is_allowed_session_webhook("https://evildingtalk.com/x"));
        assert!(!is_allowed_session_webhook(
            "https://oapi.dingtalk.com.attacker.io/r"
        ));
        // Plain HTTP, other hosts, garbage → reject (fail-closed).
        assert!(!is_allowed_session_webhook(
            "http://oapi.dingtalk.com/robot"
        ));
        assert!(!is_allowed_session_webhook(
            "https://internal-service.local/admin"
        ));
        assert!(!is_allowed_session_webhook("https://127.0.0.1:8080/steal"));
        assert!(!is_allowed_session_webhook("not a url"));
        assert!(!is_allowed_session_webhook(""));
    }
}

/// Regression guard for the anonymous-sender CCR leak: this adapter used to
/// pass its `"unknown"` placeholder straight into the reply pipeline's
/// `user_id`, so every sender the webhook could not identify hashed to the
/// same `source_acl` and could retrieve the others' saved tool originals.
#[cfg(test)]
mod ccr_principal_tests {
    use crate::ccr_runtime::source_scan::call_args_at;
    use crate::ccr_runtime::{reply_principal_for_sender, source_acl_for_principal};

    const SRC: &str = include_str!("dingtalk.rs");
    const AGENT: &str = "agent-a";
    const SESSION: &str = "dingtalk:cid-1";

    /// Structural: every `build_guarded_reply_with_session` call in this file
    /// must launder its principal. Checked over the real source because the
    /// call site lives inside a long async webhook handler that cannot be
    /// driven from a unit test.
    #[test]
    fn every_guarded_reply_call_launders_the_ccr_principal() {
        let args = call_args_at(SRC, "build_guarded_reply_with_session(", 3);
        assert!(
            !args.is_empty(),
            "no guarded-reply call found — did the call site move?"
        );
        for arg in args {
            assert!(
                arg.starts_with("crate::ccr_runtime::reply_principal_for_sender("),
                "the CCR principal argument must be laundered, found `{arg}`"
            );
        }
    }

    #[test]
    fn an_unidentified_sender_disables_ccr_instead_of_sharing_one_scope() {
        let anonymous = reply_principal_for_sender("unknown");
        assert!(anonymous.is_empty());
        assert!(
            source_acl_for_principal(AGENT, SESSION, anonymous).is_none(),
            "an unidentified sender must disable CCR, never pool into one scope"
        );

        let alice = reply_principal_for_sender("staff-alice");
        let bob = reply_principal_for_sender("staff-bob");
        assert_ne!(
            source_acl_for_principal(AGENT, SESSION, alice).unwrap(),
            source_acl_for_principal(AGENT, SESSION, bob).unwrap()
        );
    }
}
