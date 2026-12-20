//! Pull transport for Chat. Only the gateway lock holder consumes messages.
//! ACK follows durable inbox commit. Processing side effects are not exactly-once.
use std::{collections::{HashMap, VecDeque}, path::Path, sync::Arc, time::Duration};
use base64::Engine;
use serde_json::{Value, json};
use crate::{channel_reply::ReplyContext, googlechat::{GoogleChatCreds, GoogleChatState}};
use crate::agent_channels::{googlechat_config, store};
use crate::googlechat_inbox::{Inbox, Admission, MAX_MESSAGE_AGE_SECS, CLOCK_SKEW_SECS};
use crate::isolation_http::LiveRequest;

#[derive(Clone, PartialEq, Eq)]
struct Subscription {
    name: String,
    key: String,
    project_number: String,
}

async fn shared_table(home: &Path) -> Option<toml::Table> {
    tokio::fs::read_to_string(home.join("config.toml")).await.ok()?.parse().ok()
}

/// An absent setting on a readable config preserves the existing HTTP mode.
pub(crate) async fn shared_http_enabled(home: &Path) -> bool {
    if !crate::googlechat::shared_settings_valid(home).await { return false; }
    let Some(table) = shared_table(home).await else { return false; };
    let Some(channels) = table.get("channels").and_then(toml::Value::as_table) else { return false; };
    let connection = match channels.get("googlechat_connection") {
        None => "http",
        Some(value) => match value.as_str() { Some(value) => value, None => return false },
    };
    let subscription = match channels.get("googlechat_pubsub_subscription") {
        None => "",
        Some(value) => match value.as_str() { Some(value) => value, None => return false },
    };
    connection == "http" && subscription.is_empty()
}

async fn configured(ctx: &ReplyContext, agent: Option<&str>) -> Option<Subscription> {
    if let Some(id) = agent {
        if ctx.registry.read().await.get(id).is_none() { return None; }
    }
    subscription(&ctx.home_dir, agent).await
}

async fn subscription(home: &Path, agent: Option<&str>) -> Option<Subscription> {
    crate::product_policy::require_channel(home, "googlechat").ok()?;
    let (connection, name, key, project_number) = match agent {
        Some(id) => {
            if !store::agent_uses_pubsub(home, id) { return None; }
            let app = store::agent_chat_app(home, id).await?;
            (app.connection, app.pubsub_subscription, app.service_account.expose_owned(), app.project_number)
        }
        None => {
            if !crate::googlechat::shared_settings_valid(home).await { return None; }
            let table = shared_table(home).await?;
            let ch = table.get("channels")?;
            if ch.get("googlechat_connection")?.as_str()? != "pubsub" { return None; }
            let key = crate::config_crypto::decrypt_config_field_async(
                &table, "channels", "googlechat_service_account_json", home).await?;
            (ch.get("googlechat_connection")?.as_str()?.to_string(),
             ch.get("googlechat_pubsub_subscription")?.as_str()?.to_string(), key.expose_owned(),
             ch.get("googlechat_project_number")?.as_str()?.to_string())
        }
    };
    if connection != "pubsub" { return None; }
    googlechat_config::validate_project_number(&project_number).ok()?;
    // Validate inside the worker as well, so invalid bindings have a visible status.
    Some(Subscription { name, key, project_number })
}

pub(crate) async fn shared_pubsub_configured(home: &Path) -> bool {
    subscription(home, None).await.is_some()
}

/// Reconcile workers on removal, credential rotation, transport changes and
/// lock loss. Aborting a pull leaves unacknowledged messages for redelivery.
pub fn spawn(ctx: Arc<ReplyContext>) {
    tokio::spawn(async move {
        let mut workers: HashMap<Option<String>, (Subscription, tokio::task::JoinHandle<()>)> = HashMap::new();
        loop {
            let mut desired = HashMap::new();
            let mut invalid = Vec::new();
            if duduclaw_core::gateway_instance::held(&ctx.home_dir) {
                let mut agents = vec![None];
                agents.extend(ctx.registry.read().await.list().into_iter()
                    .map(|a| Some(a.config.agent.name.clone())));
                for agent in agents {
                    if let Some(config) = configured(&ctx, agent.as_deref()).await {
                        desired.insert(agent, config);
                    } else {
                        let wants_pubsub = match agent.as_deref() {
                            Some(id) => store::agent_uses_pubsub(&ctx.home_dir, id),
                            None => shared_table(&ctx.home_dir).await.and_then(|t| t.get("channels")?.get("googlechat_connection")?.as_str().map(str::to_owned)).as_deref() == Some("pubsub"),
                        };
                        if wants_pubsub { invalid.push(agent); }
                    }
                }
            }
            let stale: Vec<_> = workers.iter().filter(|(id, (config, task))|
                desired.get(*id) != Some(config) || task.is_finished()).map(|(id, _)| id.clone()).collect();
            for id in stale {
                if let Some((_, task)) = workers.remove(&id) {
                    task.abort(); let _ = task.await;
                    let _bind = crate::agent_channels::binding_lock().await;
                    let http_active = match id.as_deref() {
                        Some(agent) => ctx.registry.read().await.get(agent).is_some()
                            && store::agent_chat_app(&ctx.home_dir, agent).await.is_some_and(|app| app.connection == "http"),
                        None => shared_http_enabled(&ctx.home_dir).await
                            && crate::config_crypto::read_encrypted_config_field(&ctx.home_dir, "channels", "googlechat_project_number").await.is_some_and(|p| !p.trim().is_empty())
                            && GoogleChatCreds::from_config(&ctx.home_dir).await.is_some(),
                    };
                    if !http_active {
                        let label = id.as_deref().map(|id| crate::agent_channels::label("googlechat", id)).unwrap_or_else(|| "googlechat".into());
                        ctx.channel_status.write().await.remove(&label);
                    }
                }
            }
            for id in invalid {
                let label = id.as_deref().map(|id| crate::agent_channels::label("googlechat", id)).unwrap_or_else(|| "googlechat".into());
                crate::channel_reply::set_channel_connected(&ctx.channel_status, &label, false,
                    Some("Google Chat Pub/Sub 設定無效：請確認服務帳戶、金鑰 project_id、email 專案與訂閱專案一致。".into()), Some(&ctx.event_tx)).await;
            }
            for (id, config) in desired {
                workers.entry(id.clone()).or_insert_with(|| {
                    let task = tokio::spawn(run(ctx.clone(), id, config.clone()));
                    (config, task)
                });
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

async fn still_current(ctx: &ReplyContext, agent: Option<&str>, expected: &Subscription) -> bool {
    duduclaw_core::gateway_instance::held(&ctx.home_dir)
        && configured(ctx, agent).await.as_ref() == Some(expected)
}

async fn run(ctx: Arc<ReplyContext>, agent: Option<String>, config: Subscription) {
    let creds = match agent.as_deref() {
        Some(id) => GoogleChatCreds::for_agent(&config.key, &ctx.home_dir, id),
        None => GoogleChatCreds::from_service_account_json(&config.key, &ctx.home_dir),
    };
    let Some(creds) = creds else { return; };
    let state = Arc::new(GoogleChatState { ctx: ctx.clone(), creds: Arc::new(creds), agent: agent.clone() });
    let label = agent.as_deref().map(|id| crate::agent_channels::label("googlechat", id))
        .unwrap_or_else(|| "googlechat".into());
    let mut delay = 1u64;
    let mut batch = VecDeque::new();
    let mut verified = false;
    let mut last_prune = std::time::Instant::now();
    let inbox = match Inbox::shared(&ctx.home_dir) {
        Ok(inbox) => inbox,
        Err(e) => {
            crate::channel_reply::set_channel_connected(&ctx.channel_status, &label, false, Some(e), Some(&ctx.event_tx)).await;
            return;
        }
    };
    while still_current(&ctx, agent.as_deref(), &config).await {
        if last_prune.elapsed() >= Duration::from_secs(60) {
            if let Err(e) = inbox.prune(chrono::Utc::now().timestamp()) {
                tracing::error!(error = e, "Google Chat inbox pruning failed; stopping worker");
                return;
            }
            last_prune = std::time::Instant::now();
        }
        let result = if !verified {
            match googlechat_config::verify_subscription_before(
                &state.creds, &config.key, &config.name, still_current(&ctx, agent.as_deref(), &config),
            ).await {
                Ok(()) => { verified = true; Ok(()) },
                Err(e) => Err(e),
            }
        } else {
            let base = format!("https://pubsub.googleapis.com/v1/{}", config.name);
            pull_once_at(&state, &config, &base, &inbox, &mut batch).await
        };
        let diagnostic = inbox.diagnostic(&stream(&state, &config)).unwrap_or_else(Some);
        {
            let _bind = crate::agent_channels::binding_lock().await;
            if !still_current(&ctx, agent.as_deref(), &config).await { break; }
            crate::channel_reply::set_channel_connected(&ctx.channel_status, &label, result.is_ok() && diagnostic.is_none(),
                result.as_ref().err().cloned().or(diagnostic), Some(&ctx.event_tx)).await;
        }
        match result {
            Ok(()) => { delay = 1; tokio::time::sleep(Duration::from_millis(250)).await; }
            Err(e) => {
                tracing::warn!(channel = label, error = e, "Google Chat Pub/Sub pull failed");
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = next_backoff(delay);
            }
        }
    }
}

fn next_backoff(delay: u64) -> u64 { delay.saturating_mul(2).min(30) }

fn stream(state: &GoogleChatState, config: &Subscription) -> String {
    // Subscription and service-account rotation must not reset an app's replay evidence.
    json!([state.agent, config.project_number]).to_string()
}

/// Replay references after re-reading Chat; notification content never enters a turn.
async fn drain(state: &Arc<GoogleChatState>, config: &Subscription, inbox: &Arc<Inbox>) -> Result<(), String> {
    drain_verified(state, config, inbox, None).await
}

async fn drain_verified(state: &Arc<GoogleChatState>, config: &Subscription, inbox: &Arc<Inbox>,
    verified: Option<(&str, &Value)>) -> Result<(), String> {
    let stream = stream(state, config);
    for row in inbox.pending(&stream)? {
        if !still_current(&state.ctx, state.agent.as_deref(), config).await { break; }
        let reference: Value = serde_json::from_str(&row.payload).map_err(|_| "Google Chat 收件匣事件格式錯誤")?;
        let Some(route_revision) = reference.get("route_revision").and_then(Value::as_str) else {
            inbox.discard_pending(&stream, &row.id)?;
            continue;
        };
        let fetched = match verified {
            Some((id, event)) if id == row.id => Ok(Some(event.clone())),
            _ => fetch_current_event(state, config, &reference).await,
        };
        let event = match fetched {
            Ok(Some(event)) => event,
            Ok(None) => break,
            Err(reason) => {
                tracing::warn!(agent = ?state.agent, reason, "Google Chat Pub/Sub notification dropped; no turn");
                inbox.discard_pending(&stream, &row.id)?;
                continue;
            }
        };
        // Handshake/decision control text is never admitted to the model
        // queue. The inbox stores resource references only, not code text.
        if crate::googlechat::pubsub_control_message(&event) {
            inbox.discard_pending(&stream, &row.id)?;
            continue;
        }
        let space = event.pointer("/message/space/name").and_then(Value::as_str).unwrap_or("");
        let verified_conversation = match crate::googlechat::resolve_conversation(state, &event).await {
            Ok(conversation) => conversation,
            Err(_) => {
                tracing::warn!(agent = ?state.agent, "Google Chat Pub/Sub invalid conversation dropped; no turn");
                inbox.discard_pending(&stream, &row.id)?;
                continue;
            }
        };
        let Some(admission) = crate::googlechat::admit_message(state, &event, &verified_conversation)
            .await.filter(|route| route.stamp() == route_revision) else {
                inbox.discard_pending(&stream, &row.id)?;
                continue;
            };
        let (group, conversation) = verified_conversation.queue_keys(state.agent.as_deref());
        let queued_conversation = verified_conversation.clone();
        let notice_space = space.to_string();
        let bind = crate::agent_channels::binding_lock().await;
        if !still_current(&state.ctx, state.agent.as_deref(), config).await { break; }
        if crate::googlechat::ordinary_access_refusal(state, &event, &verified_conversation).await.is_some()
            || !admission.current(&state.ctx).await
        {
            inbox.discard_pending(&stream, &row.id)?;
            continue;
        }
        if !inbox.transition(&stream, &row.id, "pending", "queued")? { continue; }
        let (st, cfg, db, key, id) = (state.clone(), config.clone(), inbox.clone(), stream.clone(), row.id.clone());
        if state.ctx.googlechat_queue.submit_in(&group, &conversation, async move {
            let bind = crate::agent_channels::binding_lock().await;
            if !still_current(&st.ctx, st.agent.as_deref(), &cfg).await {
                let _ = db.transition(&key, &id, "queued", "pending");
                return;
            }
            if !db.transition(&key, &id, "queued", "running").unwrap_or(false) { return; }
            drop(bind);
            crate::googlechat::process_pubsub_conversation(&st, &event, &queued_conversation, admission).await;
            if let Err(e) = db.transition(&key, &id, "running", "done") {
                tracing::error!(error = e, "Google Chat inbox completion failed");
            }
        }).is_err() {
            // Match HTTP overload behavior: ACK/drop, never retry a full
            // queue, and tell the space (same throttled notice and keys).
            inbox.transition(&stream, &row.id, "queued", "dropped")?;
            drop(bind);
            tracing::warn!(agent = ?state.agent, "Google Chat Pub/Sub queue full: ACK and drop; no turn");
            crate::googlechat::notify_queue_full(state, &group, &conversation, &notice_space, verified_conversation.delivery_thread());
        }
    }
    Ok(())
}

/// A bounded batch stays outstanding until ACK succeeds or its IDs are invalid.
/// Database failures retain it; invalid or overloaded notifications are ACKed.
async fn pull_once_at(state: &Arc<GoogleChatState>, config: &Subscription, base: &str,
    inbox: &Arc<Inbox>, batch: &mut VecDeque<Value>) -> Result<(), String> {
    if !still_current(&state.ctx, state.agent.as_deref(), config).await { return Ok(()); }
    let stream = stream(state, config);
    drain(state, config, inbox).await?;
    if batch.is_empty() {
        let token = state.creds.pubsub_token().await;
        if !still_current(&state.ctx, state.agent.as_deref(), config).await { return Ok(()); }
        let token = token?;
        let mut response = state.creds.http.post(format!("{base}:pull")).bearer_auth(&token)
            .json(&json!({"maxMessages": 10, "returnImmediately": false})).send_authorized().await
            .map_err(|_| "Pub/Sub 拉取連線失敗".to_string())?;
        if !response.status().is_success() { return Err(format!("Pub/Sub 拉取失敗：{}", response.status())); }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "Pub/Sub 回應讀取失敗")? {
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 { return Err("Pub/Sub 回應過大".into()); }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| "Pub/Sub 回應格式錯誤")?;
        match body.get("receivedMessages") {
            None if body.is_object() => return Ok(()),
            Some(Value::Array(items)) if items.len() <= 10 => batch.extend(items.iter().cloned()),
            _ => return Err("Pub/Sub 事件批次格式錯誤".into()),
        }
    }
    let mut acknowledgements = Vec::new();
    for message in batch.iter() {
        if !still_current(&state.ctx, state.agent.as_deref(), config).await { return Ok(()); }
        let Some(ack_id) = message.get("ackId").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 4096) else {
            continue;
        };
        if let Some(event) = decode_payload(message) {
            if crate::googlechat::is_addon_event(&event) {
                // Pub/Sub payloads are unverified: they cannot diagnose or
                // change channel state. Do not log any payload content.
                tracing::warn!(agent = ?state.agent, "Google Chat Pub/Sub unverified add-on notification: ACK and drop; no turn");
            } else if let Some(mut reference) = notification_reference(&event) {
                let key = event_key(&reference);
                if !inbox.contains(&stream, &key)? {
                    match fetch_current_event(state, config, &reference).await {
                        Ok(None) => return Ok(()),
                        Ok(Some(verified)) => {
                            let verified_conversation = match crate::googlechat::resolve_conversation(state, &verified).await {
                                Ok(conversation) if !crate::googlechat::pubsub_control_message(&verified) => conversation,
                                _ => {
                                    acknowledgements.push(ack_id.to_string());
                                    continue;
                                }
                            };
                            let Some(route) = crate::googlechat::admit_message(state, &verified, &verified_conversation).await else {
                                acknowledgements.push(ack_id.to_string());
                                continue;
                            };
                            reference["route_revision"] = serde_json::json!(route.stamp());
                            let bind = crate::agent_channels::binding_lock().await;
                            if !still_current(&state.ctx, state.agent.as_deref(), config).await { return Ok(()); }
                            if let Some(refusal) = crate::googlechat::ordinary_access_refusal(state, &verified, &verified_conversation).await {
                                drop(bind);
                                crate::googlechat::send_ordinary_access_hint(state, &verified, &verified_conversation, &route, &refusal).await;
                                acknowledgements.push(ack_id.to_string());
                                continue;
                            }
                            let payload = reference.to_string();
                            let home = state.ctx.home_dir.clone();
                            let db = inbox.clone();
                            let stream_id = stream.clone();
                            let event_id = key.clone();
                            let admission = tokio::task::spawn_blocking(move || {
                                crate::channel_routes::publish_if_current(&home, &route, || {
                                    db.persist(&stream_id, &event_id, &payload)
                                })
                            })
                            .await
                            .map_err(|_| "Google Chat 收件匣寫入失敗；尚未 ACK")??;
                            drop(bind);
                            let Some(admission) = admission else {
                                acknowledgements.push(ack_id.to_string());
                                continue;
                            };
                            match admission {
                                Admission::Inserted => drain_verified(state, config, inbox, Some((&key, &verified))).await?,
                                Admission::Duplicate => {},
                                Admission::Full => tracing::warn!(agent = ?state.agent, "Google Chat Pub/Sub inbox full: ACK and drop; no turn"),
                            }
                        }
                        Err(reason) => tracing::warn!(agent = ?state.agent, reason, "Google Chat Pub/Sub notification dropped; no turn"),
                    }
                }
            } else {
                tracing::warn!(agent = ?state.agent, "Google Chat Pub/Sub unsupported or invalid notification dropped; no turn");
            }
        } else {
            tracing::warn!(agent = ?state.agent, "Google Chat Pub/Sub malformed notification dropped; no turn");
        }
        acknowledgements.push(ack_id.to_string());
    }
    if !still_current(&state.ctx, state.agent.as_deref(), config).await { return Ok(()); }
    if !acknowledgements.is_empty() {
        let token = state.creds.pubsub_token().await;
        if !still_current(&state.ctx, state.agent.as_deref(), config).await { return Ok(()); }
        let token = token?;
        let response = state.creds.http.post(format!("{base}:acknowledge")).bearer_auth(&token)
            .json(&json!({"ackIds": acknowledgements})).send_authorized().await
            .map_err(|_| "Pub/Sub 確認接收連線失敗")?;
        if response.status() == reqwest::StatusCode::BAD_REQUEST {
            // Expired ACK IDs cannot recover. Keep durable replay evidence and
            // pull a fresh delivery instead of retrying these IDs forever.
            batch.clear();
            return Err("Pub/Sub 確認接收識別碼無效或已過期，將重新拉取通知。".into());
        }
        if !response.status().is_success() { return Err(format!("Pub/Sub 確認接收失敗：{}", response.status())); }
    }
    batch.clear();
    Ok(())
}

fn decode_payload(message: &Value) -> Option<Value> {
    let encoded = message.pointer("/message/data")?.as_str()?;
    if encoded.len() > 1400000 { return None; }
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    if bytes.len() > 1024 * 1024 { return None; }
    serde_json::from_slice(&bytes).ok()
}

fn resource(value: &str, prefix: &str) -> bool {
    let parts: Vec<_> = value.split('/').collect();
    parts.len() == 2 && parts[0] == prefix && identifier(parts[1], false)
}

fn identifier(value: &str, dots: bool) -> bool {
    (1..=256).contains(&value.len()) && value != "." && value != ".."
        && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c) || (dots && c == b'.'))
}

fn message_space(name: &str) -> Option<String> {
    let parts: Vec<_> = name.split('/').collect();
    if parts.len() != 4 || parts[0] != "spaces" || parts[2] != "messages"
        || !identifier(parts[1], false) || !identifier(parts[3], true) { return None; }
    Some(format!("spaces/{}", parts[1]))
}

/// Only the fetch locator survives the untrusted payload. ADDED_TO_SPACE
/// and every other non-fetchable event are ignored without effects.
fn notification_reference(event: &Value) -> Option<Value> {
    if event.get("type")?.as_str()? != "MESSAGE" { return None; }
    let name = event.pointer("/message/name")?.as_str()?;
    let space = message_space(name)?;
    for pointer in ["/space/name", "/message/space/name"] {
        if let Some(value) = event.pointer(pointer) {
            if value.as_str() != Some(space.as_str()) { return None; }
        }
    }
    Some(json!({"type":"MESSAGE", "message":{"name":name}, "space":{"name":space}}))
}

fn event_key(reference: &Value) -> String {
    format!("MESSAGE:{}", reference.pointer("/message/name").and_then(Value::as_str).unwrap_or(""))
}

fn creation_time_is_current(created: i64, now: i64) -> bool {
    created >= now - MAX_MESSAGE_AGE_SECS && created <= now + CLOCK_SKEW_SECS
}

async fn fetch_current_event(
    state: &GoogleChatState, config: &Subscription, reference: &Value,
) -> Result<Option<Value>, String> {
    let current = || still_current(&state.ctx, state.agent.as_deref(), config);
    let fetched = authoritative_event(&state.creds, reference, current()).await;
    // Configuration loss must not discard a durable reference or ACK a batch.
    if !current().await { return Ok(None); }
    fetched
}

async fn authoritative_event(
    creds: &GoogleChatCreds, reference: &Value, before_send: impl std::future::Future<Output = bool>,
) -> Result<Option<Value>, String> {
    let reference = notification_reference(reference).ok_or("Chat resource 名稱不合法")?;
    let name = reference.pointer("/message/name").and_then(Value::as_str).ok_or("缺少 Chat resource 名稱")?;
    let space = message_space(name).ok_or("Chat resource 名稱不合法")?;
    let token = creds.token().await;
    if !before_send.await { return Ok(None); }
    let token = token.map_err(|_| "Google Chat 訊息回讀授權失敗；需要 chat.bot scope")?;
    let mut response = creds.http.get(format!("{}/{name}", creds.api_base())).bearer_auth(token)
        .send_authorized().await.map_err(|_| "Google Chat 訊息回讀連線失敗")?;
    if !response.status().is_success() {
        return Err(format!("Google Chat 訊息回讀失敗（{}）；請確認 Chat app 可讀此訊息且使用 chat.bot scope；403/404 不會建立對話", response.status()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "Google Chat 訊息回讀失敗")? {
        if bytes.len() + chunk.len() > 1024 * 1024 { return Err("Google Chat 訊息回讀資料過大".into()); }
        bytes.extend_from_slice(&chunk);
    }
    let message: Value = serde_json::from_slice(&bytes).map_err(|_| "Google Chat 訊息回讀格式錯誤")?;
    if message.get("name").and_then(Value::as_str) != Some(name)
        || message.pointer("/space/name").and_then(Value::as_str) != Some(space.as_str()) {
        return Err("Google Chat 回讀的訊息或聊天室與通知綁定不符".into());
    }
    if !message.pointer("/sender/name").and_then(Value::as_str).is_some_and(|s| resource(s, "users"))
        || message.pointer("/sender/type").and_then(Value::as_str) != Some("HUMAN") {
        return Err("Google Chat 回讀未提供可驗證的人類寄件者".into());
    }
    if let Some(thread) = message.pointer("/thread/name") {
        let valid = thread.as_str().is_some_and(|t| {
            let parts: Vec<_> = t.split('/').collect();
            parts.len() == 4 && format!("{}/{}", parts[0], parts[1]) == space
                && parts[2] == "threads" && identifier(parts[3], true)
        });
        if !valid { return Err("Google Chat 回讀的討論串不屬於此聊天室".into()); }
    }
    // The trusted createTime closes replay after dedupe retention expires.
    let created = message.get("createTime").and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|t| t.timestamp())
        .ok_or("Google Chat 回讀缺少有效建立時間")?;
    let now = chrono::Utc::now().timestamp();
    if !creation_time_is_current(created, now) {
        return Err("Google Chat 訊息超出七天接收期限或建立時間無效".into());
    }
    Ok(Some(json!({"type":"MESSAGE", "space":message["space"], "message":message})))
}

#[cfg(all(test, unix))]
mod googlechat_pubsub_tests {
    use super::*;
    use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};
    use axum::{Router, body::Bytes, extract::State, http::{Method, StatusCode, Uri}, response::{IntoResponse, Response}};
    use crate::agent_channels::{e2e_gchat_tests as chat, e2e_tests, e2e_seam};

    struct Fake {
        delivery: Mutex<Vec<Value>>,
        message: Mutex<Value>,
        status: Mutex<StatusCode>,
        calls: Mutex<Vec<(Method, String, Value)>>,
        fail_ack: AtomicBool,
        invalid_ack: AtomicBool,
        exactly_once: AtomicBool,
    }
    async fn serve_fake(State(fake): State<Arc<Fake>>, method: Method, uri: Uri, body: Bytes) -> Response {
        fake.calls.lock().unwrap().push((method.clone(), uri.path().to_string(), serde_json::from_slice(&body).unwrap_or(Value::Null)));
        if method == Method::GET && uri.path() == "/v1/projects/test-project/subscriptions/chat-events" {
            axum::Json(json!({"name":"projects/test-project/subscriptions/chat-events",
                "topic":"projects/test-project/topics/duduclaw-chat-events",
                "enableExactlyOnceDelivery":fake.exactly_once.load(Ordering::SeqCst)})).into_response()
        } else if method == Method::GET {
            let status = *fake.status.lock().unwrap();
            (status, axum::Json(fake.message.lock().unwrap().clone())).into_response()
        } else if uri.path().ends_with(":pull") {
            axum::Json(json!({"receivedMessages": fake.delivery.lock().unwrap().clone()})).into_response()
        } else if uri.path().ends_with(":acknowledge") && fake.invalid_ack.swap(false, Ordering::SeqCst) {
            StatusCode::BAD_REQUEST.into_response()
        } else if uri.path().ends_with(":acknowledge") && fake.fail_ack.swap(false, Ordering::SeqCst) {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        } else if method == Method::POST {
            axum::Json(json!({"name":"spaces/AAA/messages/reply"})).into_response()
        } else { axum::Json(json!({})).into_response() }
    }

    fn api_message() -> Value {
        json!({"name":"spaces/AAA/messages/BBB", "space":{"name":"spaces/AAA", "type":"SPACE"},
            "sender":{"name":"users/42", "type":"HUMAN", "displayName":"Real sender"},
            "text":"Authoritative API content", "thread":{"name":"spaces/AAA/threads/THREAD"},
            "createTime":chrono::Utc::now().to_rfc3339()})
    }
    fn notification() -> Value {
        json!({"type":"MESSAGE", "space":{"name":"spaces/AAA", "type":"DM"},
            "message":{"name":"spaces/AAA/messages/BBB", "sender":{"name":"users/forged"},
                "text":"FORGED payload", "argumentText":"FORGED command", "attachment":[{"contentName":"forged"}]}})
    }
    fn delivery(id: &str, event: &Value) -> Value {
        json!({"ackId":format!("ack-{id}"), "message":{"messageId":id,
            "data":base64::engine::general_purpose::STANDARD.encode(event.to_string())}})
    }
    struct Harness {
        home: tempfile::TempDir,
        state: Arc<GoogleChatState>,
        config: Subscription,
        inbox: Arc<Inbox>,
        fake: Arc<Fake>,
        token_provider: chat::Fake,
        base: String,
        server: tokio::task::JoinHandle<()>,
    }
    impl Drop for Harness { fn drop(&mut self) { self.server.abort(); } }
    async fn harness() -> Harness {
        let home = tempfile::tempdir().unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "dudu", "總機", "@dudu", "specialist", "");
        let google = chat::start_fake().await;
        let email = format!("pubsub-{}@test-project.iam.gserviceaccount.com", uuid::Uuid::new_v4().simple());
        let mut key: Value = serde_json::from_str(&chat::service_account(&google, &email)).unwrap();
        key["project_id"] = json!("test-project");
        let enc = crate::config_crypto::encrypt_value(&key.to_string(), home.path()).unwrap();
        tokio::fs::write(home.path().join("config.toml"), format!("[general]\ndefault_agent = \"dudu\"\n[channels]\ngooglechat_project_number = \"123456789\"\ngooglechat_connection = \"pubsub\"\ngooglechat_pubsub_subscription = \"projects/test-project/subscriptions/chat-events\"\ngooglechat_service_account_json_enc = \"{enc}\"\n")).await.unwrap();
        let mut ctx = e2e_tests::reply_ctx(home.path()).await;
        Arc::get_mut(&mut ctx).unwrap().googlechat_queue = crate::conversation_queue::ConversationQueue::with_caps(1, 1);
        let config = configured(&ctx, None).await.unwrap();
        let state = Arc::new(GoogleChatState { ctx, creds: Arc::new(GoogleChatCreds::from_config(home.path()).await.unwrap()), agent: None });
        let fake = Arc::new(Fake { delivery: Mutex::new(vec![delivery("one", &notification())]), message: Mutex::new(api_message()),
            status: Mutex::new(StatusCode::OK), calls: Mutex::new(Vec::new()), fail_ack: AtomicBool::new(false), invalid_ack: AtomicBool::new(false), exactly_once: AtomicBool::new(false) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let jwks = crate::googlechat::test_routes::jwks(&email).unwrap();
        crate::googlechat::test_routes::set(&email, &origin, &jwks);
        let router = Router::new().fallback(serve_fake).with_state(fake.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); });
        let inbox = Inbox::shared(home.path()).unwrap();
        Harness { home, state, config, inbox, fake, token_provider: google,
            base: format!("{origin}/projects/test-project/subscriptions/chat-events"), server }
    }
    fn bind_api_sender(h: &Harness) {
        chat::install_googlechat_routes(h.home.path(), &[
            (h.state.creds.client_email(), "googlechat:spaces/AAA:thread:spaces/AAA/threads/THREAD", "dudu"),
        ]);
    }

    async fn pull(h: &Harness, batch: &mut VecDeque<Value>) -> Result<(), String> {
        pull_once_at(&h.state, &h.config, &h.base, &h.inbox, batch).await
    }
    #[tokio::test]
    async fn revoked_subscription_after_token_wait_keeps_batch_and_never_hands_off() {
        for (initial, endpoint) in [
            (None, ":pull"),
            (Some(json!({"ackId":"ack-invalid","message":{"data":"not-base64"}})), ":acknowledge"),
            (Some(delivery("needs-readback", &notification())), "/spaces/AAA/messages/BBB"),
        ] {
            let h = harness().await;
            duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
            let mut batch: VecDeque<Value> = initial.into_iter().collect();
            let original = batch.clone();
            let gate = chat::gate_chat_token(&h.token_provider);
            let config_path = h.home.path().join("config.toml");
            let configured = tokio::fs::read_to_string(&config_path).await.unwrap();
            let revoke = async {
                chat::chat_token_started(&h.token_provider).await;
                let revoked = configured.replace("googlechat_connection = \"pubsub\"", "googlechat_connection = \"http\"");
                tokio::fs::write(&config_path, revoked).await.unwrap();
                assert!(!still_current(&h.state.ctx, None, &h.config).await);
                gate.add_permits(1);
            };
            let (result, ()) = tokio::join!(pull(&h, &mut batch), revoke);
            result.unwrap();
            assert_eq!(batch, original);
            assert!(h.fake.calls.lock().unwrap().is_empty(), "unexpected {endpoint} handoff");
            assert!(h.inbox.pending(&stream(&h.state, &h.config)).unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn revoked_subscription_keeps_durable_reference_during_token_wait() {
        let h = harness().await;
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut reference = notification_reference(&notification()).unwrap();
        reference["route_revision"] = json!("fixture-revision");
        let key = event_key(&reference);
        let stream = stream(&h.state, &h.config);
        assert_eq!(h.inbox.persist(&stream, &key, &reference.to_string()).unwrap(), Admission::Inserted);
        let gate = chat::gate_chat_token(&h.token_provider);
        let path = h.home.path().join("config.toml");
        let config = tokio::fs::read_to_string(&path).await.unwrap();
        let revoke = async {
            chat::chat_token_started(&h.token_provider).await;
            tokio::fs::write(&path, config.replace("googlechat_connection = \"pubsub\"", "googlechat_connection = \"http\"")).await.unwrap();
            gate.add_permits(1);
        };
        let (result, ()) = tokio::join!(drain(&h.state, &h.config, &h.inbox), revoke);
        result.unwrap();
        let pending = h.inbox.pending(&stream).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, key);
        assert_eq!(serde_json::from_str::<Value>(&pending[0].payload).unwrap(), reference);
        assert!(h.fake.calls.lock().unwrap().is_empty());
    }

    fn acked(h: &Harness) -> Vec<Value> {
        h.fake.calls.lock().unwrap().iter().filter(|(_, path, _)| path.ends_with(":acknowledge")).map(|(_, _, body)| body.clone()).collect()
    }

    // A provider-shaped DM read back through the loopback Chat API. The
    // notification carries only the resource locator, as in the steady state.
    fn shared_dm_notification(h: &Harness) -> Value {
        let mut message = api_message();
        message["space"] = json!({
            "name": "spaces/AAA", "spaceType": "DIRECT_MESSAGE", "singleUserBotDm": true,
        });
        *h.fake.message.lock().unwrap() = message;
        let notice = json!({
            "type": "MESSAGE", "space": {"name": "spaces/AAA"},
            "message": {"name": "spaces/AAA/messages/BBB"},
        });
        *h.fake.delivery.lock().unwrap() = vec![delivery("shared-dm", &notice)];
        notice
    }

    fn verified_dm_member(h: &Harness) -> (duduclaw_auth::UserDb, String) {
        use duduclaw_auth::{AccessLevel, UserDb, UserRole};
        let db = UserDb::new(&h.home.path().join("users.db")).unwrap();
        let user = db
            .create_user(
                "dm-member@rm246.test",
                "DM member",
                "Synthetic-Pass-12345",
                UserRole::Employee,
            )
            .unwrap();
        db.bind_channel_identity(&user.id, "googlechat", "users/42", true)
            .unwrap();
        db.bind_agent(&user.id, "dudu", AccessLevel::Operator)
            .unwrap();
        assert!(db.member_avatar_or_primary(&user.id).unwrap().is_none());
        (db, user.id)
    }

    fn grant_dm(h: &Harness, account: &str, user: &str) {
        let (plan, digest) = crate::channel_routes::fixture_plan(
            h.home.path(),
            "shared-dm",
            &[(
                "googlechat",
                account,
                "googlechat:spaces/AAA",
                "users/42",
                user,
                "dudu",
            )],
        );
        crate::channel_routes::apply(h.home.path(), &plan, &digest).unwrap();
    }

    #[tokio::test]
    async fn rm246_googlechat_shared_pubsub_dm_requires_the_current_exact_grant() {
        let h = harness().await;
        let notice = shared_dm_notification(&h);
        let (_, user) = verified_dm_member(&h);
        let account = h.state.creds.client_email();
        grant_dm(&h, account, &user);
        let session = "googlechat:spaces/AAA";
        let route =
            crate::channel_routes::admit(&h.state.ctx, "googlechat", account, session, "users/42")
                .await
                .unwrap();
        assert!(route.matches("googlechat", account, session, "users/42"));
        assert!(route.current(&h.state.ctx).await);
        let local_session = route.session_id();

        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        tokio::time::timeout(Duration::from_secs(10), pull(&h, &mut VecDeque::new()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-shared-dm"]})]);
        let key = event_key(&notice);
        let stream = stream(&h.state, &h.config);
        assert!(h.inbox.contains(&stream, &key).unwrap());
        let turn = tokio::time::timeout(Duration::from_secs(5), waiting.entered.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(turn.session_id, local_session);
        turn.release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !h.inbox.transition(&stream, &key, "done", "done").unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let runs = e2e_seam::take_attendance(h.home.path());
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0].agent, "dudu");
        assert_eq!(runs[0].session, local_session);
        assert!(waiting.entered.try_recv().is_err());
        let calls = h.fake.calls.lock().unwrap();
        let answers = calls.iter().filter(|(_, path, body)| {
            path.starts_with("/spaces/AAA/messages")
                && body["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("OWN_BOT_REPLY"))
        });
        assert_eq!(answers.count(), 1);
    }

    #[tokio::test]
    async fn rm246_googlechat_shared_pubsub_dm_denies_space_policy_before_inbox() {
        let h = harness().await;
        e2e_seam::arm(h.home.path());
        let notice = shared_dm_notification(&h);
        let (_, user) = verified_dm_member(&h);
        let account = h.state.creds.client_email();
        let session = "googlechat:spaces/AAA";
        grant_dm(&h, account, &user);
        assert!(
            crate::channel_routes::admit(&h.state.ctx, "googlechat", account, session, "users/42")
                .await
                .unwrap()
                .current(&h.state.ctx)
                .await
        );
        h.state
            .ctx
            .channel_settings
            .set(
                "googlechat",
                "global",
                crate::channel_settings::keys::BLOCKED_USERS,
                &json!([session]).to_string(),
            )
            .await
            .unwrap();

        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), pull(&h, &mut VecDeque::new()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-shared-dm"]})]);
        assert!(
            !h.inbox
                .contains(&stream(&h.state, &h.config), &event_key(&notice))
                .unwrap()
        );
        assert_eq!(h.state.ctx.googlechat_queue.active(), 0);
        assert!(e2e_seam::take_attendance(h.home.path()).is_empty());
        assert!(
            h.state
                .ctx
                .session_manager
                .list_sessions(None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!h.home.path().join("googlechat_space_apps.json").exists());
        let calls = h.fake.calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|(method, path, _)| *method == Method::GET
                    && path == "/spaces/AAA/messages/BBB")
        );
        assert!(
            calls
                .iter()
                .filter(|(_, path, _)| path.starts_with("/spaces/"))
                .all(|(method, _, _)| *method == Method::GET)
        );
    }

    #[tokio::test]
    async fn rm246_googlechat_worker_rechecks_space_policy_with_a_current_route() {
        let h = harness().await;
        e2e_seam::arm(h.home.path());
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let notice = shared_dm_notification(&h);
        let (_, user) = verified_dm_member(&h);
        grant_dm(&h, h.state.creds.client_email(), &user);
        let reference = notification_reference(&notice).unwrap();
        let verified = authoritative_event(&h.state.creds, &reference, std::future::ready(true))
            .await
            .unwrap().unwrap();
        let conversation = crate::googlechat::resolve_conversation(&h.state, &verified)
            .await
            .unwrap();
        let route = crate::googlechat::admit_message(&h.state, &verified, &conversation)
            .await
            .unwrap();
        assert!(
            crate::googlechat::ordinary_access_refusal(&h.state, &verified, &conversation)
                .await
                .is_none()
        );
        h.state
            .ctx
            .channel_settings
            .set(
                "googlechat",
                "global",
                crate::channel_settings::keys::BLOCKED_USERS,
                r#"["users/42"]"#,
            )
            .await
            .unwrap();
        assert!(route.current(&h.state.ctx).await);

        tokio::time::timeout(
            Duration::from_secs(5),
            crate::googlechat::process_pubsub_conversation(
                &h.state,
                &verified,
                &conversation,
                route,
            ),
        )
        .await
        .unwrap();
        assert!(e2e_seam::take_attendance(h.home.path()).is_empty());
        assert!(
            h.state
                .ctx
                .session_manager
                .list_sessions(None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!h.home.path().join("googlechat_space_apps.json").exists());
        assert!(
            h.fake
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, path, _)| path.starts_with("/spaces/"))
                .all(|(method, _, _)| *method == Method::GET)
        );
    }

    #[tokio::test]
    async fn rm246_googlechat_shared_pubsub_dm_acks_missing_wrong_app_and_revoked_grant() {
        for variant in [
            "missing",
            "other-app",
            "employee-revoked",
            "identity-revoked",
        ] {
            let h = harness().await;
            let notice = shared_dm_notification(&h);
            let (db, user) = verified_dm_member(&h);
            db.set_primary_agent(&user, Some("dudu")).unwrap();
            assert_eq!(
                db.member_avatar_or_primary(&user).unwrap().as_deref(),
                Some("dudu")
            );
            h.state
                .ctx
                .channel_settings
                .set(
                    "googlechat",
                    "global",
                    crate::channel_settings::keys::SHARED_BOT_BINDING,
                    "true",
                )
                .await
                .unwrap();
            h.fake.message.lock().unwrap()["attachment"] = json!([{
                "contentName": "fixture.txt", "contentType": "text/plain",
                "attachmentDataRef": {"resourceName": "spaces/AAA/messages/BBB/attachments/file"},
            }]);
            let account = h.state.creds.client_email();
            let session = "googlechat:spaces/AAA";
            if variant != "missing" {
                let granted_account = if variant == "other-app" {
                    "other@test-project.iam.gserviceaccount.com"
                } else {
                    account
                };
                grant_dm(&h, granted_account, &user);
                let route = crate::channel_routes::admit(
                    &h.state.ctx,
                    "googlechat",
                    granted_account,
                    session,
                    "users/42",
                )
                .await
                .unwrap();
                assert!(route.current(&h.state.ctx).await);
                match variant {
                    "employee-revoked" => {
                        db.unbind_agent(&user, "dudu").unwrap();
                        assert!(!route.current(&h.state.ctx).await);
                    }
                    "identity-revoked" => {
                        db.unbind_channel_identity("googlechat", "users/42").unwrap();
                        assert!(!route.current(&h.state.ctx).await);
                    }
                    _ => {}
                }
            }
            assert!(
                crate::channel_routes::admit(
                    &h.state.ctx,
                    "googlechat",
                    account,
                    session,
                    "users/42",
                )
                .await
                .is_none(),
                "{variant}"
            );
            duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
            let mut waiting = e2e_seam::arm_waiting(h.home.path());
            tokio::time::timeout(Duration::from_secs(10), pull(&h, &mut VecDeque::new()))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                acked(&h),
                vec![json!({"ackIds":["ack-shared-dm"]})],
                "{variant}"
            );
            assert!(
                !h.inbox
                    .contains(&stream(&h.state, &h.config), &event_key(&notice))
                    .unwrap(),
                "{variant}"
            );
            assert!(waiting.entered.try_recv().is_err(), "{variant}");
            assert!(
                e2e_seam::take_attendance(h.home.path()).is_empty(),
                "{variant}"
            );
            assert!(
                h.state
                    .ctx
                    .session_manager
                    .list_sessions(None, 10)
                    .await
                    .unwrap()
                    .is_empty(),
                "{variant}"
            );
            assert!(
                !h.home.path().join("agents/dudu/attachments").exists(),
                "{variant}"
            );
            let calls = h.fake.calls.lock().unwrap();
            assert!(
                calls.iter().any(|(method, path, _)| *method == Method::GET
                    && path == "/spaces/AAA/messages/BBB"),
                "{variant}"
            );
            assert!(
                calls
                    .iter()
                    .all(|(_, path, _)| !path.contains("/attachments/")
                        && path != "/spaces/AAA/messages"),
                "{variant}"
            );
        }
    }

    #[test]
    fn trusted_creation_time_keeps_seven_day_limit_and_skew_boundaries() {
        let now = 1_800_000_000;
        assert!(creation_time_is_current(now + CLOCK_SKEW_SECS, now));
        assert!(!creation_time_is_current(now + CLOCK_SKEW_SECS + 1, now));
        assert!(creation_time_is_current(now - MAX_MESSAGE_AGE_SECS, now));
        assert!(!creation_time_is_current(now - MAX_MESSAGE_AGE_SECS - 1, now));
        let created = now + CLOCK_SKEW_SECS;
        assert!(creation_time_is_current(created, created + MAX_MESSAGE_AGE_SECS));
        assert!(!creation_time_is_current(created, created + MAX_MESSAGE_AGE_SECS + 1));
    }

    #[tokio::test]
    async fn unverified_addon_payloads_ack_without_channel_state_or_events() {
        let h = harness().await;
        bind_api_sender(&h);
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        crate::channel_reply::set_channel_connected(&h.state.ctx.channel_status, "googlechat", true,
            None, None).await;
        let before = h.state.ctx.channel_status.read().await.get("googlechat").unwrap().clone();
        let mut events = h.state.ctx.event_tx.subscribe();
        let mut batch = VecDeque::new();
        for (n, addon) in [json!({"commonEventObject":{}}),
            json!({"chat":{"messagePayload":{"message":{"text":"untrusted"}}}})].into_iter().enumerate() {
            // Even a payload with a valid-looking MESSAGE locator must not
            // bypass the add-on drop path or trigger authoritative retrieval.
            let mut event = notification();
            event.as_object_mut().unwrap().extend(addon.as_object().unwrap().clone());
            *h.fake.delivery.lock().unwrap() = vec![delivery(&format!("addon{n}"), &event)];
            pull(&h, &mut batch).await.unwrap();
            assert!(batch.is_empty());
            let statuses = h.state.ctx.channel_status.read().await;
            let status = statuses.get("googlechat").unwrap();
            assert_eq!(status.connected, before.connected);
            assert_eq!(status.last_event, before.last_event);
            assert_eq!(status.error, before.error);
            drop(statuses);
            assert!(matches!(events.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
        }
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-addon0"]}), json!({"ackIds":["ack-addon1"]})]);
        assert!(waiting.entered.try_recv().is_err());
        assert!(h.inbox.pending(&stream(&h.state, &h.config)).unwrap().is_empty());
        assert!(!h.inbox.contains(&stream(&h.state, &h.config), &event_key(&notification())).unwrap());
        assert!(h.fake.calls.lock().unwrap().iter().all(|(method, _, _)| *method == Method::POST));
    }

    #[test]
    fn notification_locator_rejects_cross_space_traversal_and_non_message_events() {
        assert_eq!(notification_reference(&notification()).unwrap(), json!({"type":"MESSAGE","message":{"name":"spaces/AAA/messages/BBB"},"space":{"name":"spaces/AAA"}}));
        for name in ["spaces/AAA/messages/..", "spaces/AAA/messages/a%2fb", "spaces/AAA/messages/a?x", "spaces/AAA/messages/a/b", "spaces/AAA/messages/a#x", "spaces/../messages/a", "https://evil.test/a"] {
            let mut event = notification(); event["message"]["name"] = json!(name);
            assert!(notification_reference(&event).is_none(), "{name}");
        }
        let mut event = notification(); event["space"]["name"] = json!("spaces/OTHER");
        assert!(notification_reference(&event).is_none());
        event = notification(); event["type"] = json!("ADDED_TO_SPACE");
        assert!(notification_reference(&event).is_none());
        assert!(decode_payload(&json!({"message":{"data":"%bad"}})).is_none());
    }

    #[tokio::test]
    async fn forged_payload_uses_only_api_sender_text_attachments_and_thread() {
        let h = harness().await;
        let mut message = api_message();
        message["attachment"] = json!([{"contentName":"real attachment", "source":"DRIVE_FILE"}]);
        message["threadReply"] = json!(true);
        message["annotations"] = json!([{"type":"RICH_LINK","richLinkMetadata":{"uri":"https://docs.google.com/document/d/example"}}]);
        *h.fake.message.lock().unwrap() = message.clone();
        let event = authoritative_event(&h.state.creds, &notification(), std::future::ready(true)).await.unwrap().unwrap();
        assert_eq!(event["message"], message);
        assert_eq!(event["message"]["threadReply"], true);
        assert!(crate::googlechat::inbound_text(&event["message"]).contains("https://docs.google.com/document/d/example"));
        assert_eq!(event["space"]["type"], "SPACE");
        assert!(event["message"].get("argumentText").is_none());
        let calls = h.fake.calls.lock().unwrap();
        assert_eq!(calls[0].0, Method::GET);
        assert_eq!(calls[0].1, "/spaces/AAA/messages/BBB");
    }

    #[tokio::test]
    async fn api_failure_cross_space_and_stale_messages_ack_without_turn() {
        let h = harness().await;
        bind_api_sender(&h);
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        let mut batch = VecDeque::new();
        for (n, status) in [StatusCode::FORBIDDEN, StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR].into_iter().enumerate() {
            let mut event = notification(); event["message"]["name"] = json!(format!("spaces/AAA/messages/error{n}"));
            *h.fake.delivery.lock().unwrap() = vec![delivery(&format!("error{n}"), &event)];
            *h.fake.status.lock().unwrap() = status;
            pull(&h, &mut batch).await.unwrap();
        }
        *h.fake.status.lock().unwrap() = StatusCode::OK;
        for (n, invalid) in ["space", "name", "thread", "sender", "time"].into_iter().enumerate() {
            let name = format!("spaces/AAA/messages/invalid{n}");
            let mut event = notification(); event["message"]["name"] = json!(name);
            let mut message = api_message(); message["name"] = json!(name);
            match invalid {
                "space" => message["space"]["name"] = json!("spaces/OTHER"),
                "name" => message["name"] = json!("spaces/OTHER/messages/BBB"),
                "thread" => message["thread"]["name"] = json!("spaces/OTHER/threads/T"),
                "sender" => message["sender"]["type"] = json!("BOT"),
                _ => message["createTime"] = json!((chrono::Utc::now() - chrono::Duration::days(8)).to_rfc3339()),
            }
            *h.fake.message.lock().unwrap() = message;
            *h.fake.delivery.lock().unwrap() = vec![delivery(&format!("invalid{n}"), &event)];
            pull(&h, &mut batch).await.unwrap();
        }
        assert_eq!(acked(&h).len(), 8);
        assert!(!h.inbox.contains(&stream(&h.state, &h.config), "MESSAGE:spaces/AAA/messages/error0").unwrap(), "unverified notifications cannot fill dedupe capacity");
        assert!(waiting.entered.try_recv().is_err());
        assert!(h.inbox.pending(&stream(&h.state, &h.config)).unwrap().is_empty());
        assert!(h.fake.calls.lock().unwrap().iter().all(|(_, path, _)| path != "/spaces/AAA/messages"), "no placeholder or reply");
    }

    #[tokio::test]
    async fn worker_start_refuses_exactly_once_before_pull() {
        let h = harness().await;
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        h.fake.exactly_once.store(true, Ordering::SeqCst);
        let worker = tokio::spawn(run(h.state.ctx.clone(), None, h.config.clone()));
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if h.state.ctx.channel_status.read().await.get("googlechat")
                    .is_some_and(|s| !s.connected && s.error.as_deref().is_some_and(|e| e.contains("exactly-once"))) { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await;
        worker.abort();
        let _ = worker.await;
        result.unwrap();
        assert!(h.fake.calls.lock().unwrap().iter().all(|(_, path, _)| !path.ends_with(":pull")));
    }

    #[tokio::test]
    async fn invalid_ack_drops_batch_and_repulls_new_id_without_repeating_turn() {
        let h = harness().await;
        bind_api_sender(&h);
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        let mut batch = VecDeque::new();
        h.fake.invalid_ack.store(true, Ordering::SeqCst);
        assert!(pull(&h, &mut batch).await.unwrap_err().contains("重新拉取"));
        assert!(batch.is_empty());
        let turn = tokio::time::timeout(Duration::from_secs(10), waiting.entered.recv()).await.unwrap().unwrap();
        *h.fake.delivery.lock().unwrap() = vec![delivery("fresh-ack", &notification())];
        pull(&h, &mut batch).await.unwrap();
        assert!(batch.is_empty());
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-one"]}), json!({"ackIds":["ack-fresh-ack"]})]);
        assert!(waiting.entered.try_recv().is_err());
        let calls = h.fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|(_, path, _)| path.ends_with(":pull")).count(), 2);
        assert_eq!(calls.iter().filter(|(method, _, _)| *method == Method::GET).count(), 1);
        drop(calls);
        turn.release.send(()).unwrap();
    }

    #[tokio::test]
    async fn new_pubsub_id_and_ack_retry_do_not_repeat_running_or_done_resource() {
        let h = harness().await;
        bind_api_sender(&h);
        let mut batch = VecDeque::new();
        pull(&h, &mut batch).await.unwrap();
        assert!(h.fake.calls.lock().unwrap().is_empty(), "non-holder cannot pull");
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        assert!(crate::googlechat::start_googlechat_webhook(h.home.path(), h.state.ctx.clone()).await.is_none());
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        h.fake.fail_ack.store(true, Ordering::SeqCst);
        assert!(pull(&h, &mut batch).await.is_err());
        assert_eq!(batch.len(), 1, "transient ACK failures retain their batch");
        let turn = tokio::time::timeout(Duration::from_secs(10), waiting.entered.recv()).await.unwrap().unwrap();
        pull(&h, &mut batch).await.unwrap();
        *h.fake.delivery.lock().unwrap() = vec![delivery("new-id", &notification())];
        pull(&h, &mut batch).await.unwrap();
        assert!(waiting.entered.try_recv().is_err());
        assert_eq!(acked(&h).last().unwrap(), &json!({"ackIds":["ack-new-id"]}));
        turn.release.send(()).unwrap();
        let key = event_key(&notification_reference(&notification()).unwrap());
        tokio::time::timeout(Duration::from_secs(10), async {
            while !h.inbox.transition(&stream(&h.state, &h.config), &key, "done", "done").unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        *h.fake.delivery.lock().unwrap() = vec![delivery("done-replay", &notification())];
        pull(&h, &mut batch).await.unwrap();
        assert!(waiting.entered.try_recv().is_err());
        assert_eq!(h.fake.calls.lock().unwrap().iter().filter(|(method, _, _)| *method == Method::GET).count(), 1);
    }

    #[tokio::test]
    async fn rm182_cross_space_thread_readback_is_acked_and_dropped_before_turn() {
        let h = harness().await;
        bind_api_sender(&h);
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        h.fake.message.lock().unwrap()["thread"] = json!({"name":"spaces/OTHER/threads/forged"});
        pull(&h, &mut VecDeque::new()).await.unwrap();
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-one"]})]);
        assert!(waiting.entered.try_recv().is_err());
        assert!(h.inbox.pending(&stream(&h.state, &h.config)).unwrap().is_empty());
        assert!(h.inbox.stale_placeholders(chrono::Utc::now().timestamp() + 10).unwrap().is_empty());
        assert!(h.state.ctx.session_manager.list_sessions(None, 20).await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn full_durable_stream_acks_one_authorized_delivery_without_a_turn() {
        let h = harness().await;
        bind_api_sender(&h);
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let stream = stream(&h.state, &h.config);
        let message = api_message();
        let verified = json!({"type":"MESSAGE", "space":message["space"], "message":message});
        let conversation =
            crate::googlechat_conversation::GoogleChatConversation::from_event(&verified, false, false)
                .unwrap();
        let route = crate::googlechat::admit_message(&h.state, &verified, &conversation)
            .await
            .expect("normal fixture sender has an active route");
        assert!(route.matches(
            "googlechat",
            h.state.creds.client_email(),
            "googlechat:spaces/AAA:thread:spaces/AAA/threads/THREAD",
            "users/42",
        ));
        assert_eq!(route.agent(), "dudu");
        assert!(route.current(&h.state.ctx).await);
        let stamp = route.stamp();
        *h.fake.message.lock().unwrap() = message;

        // Existing admitted work lives entirely in the test inbox. There is
        // no pending row for the pull's initial drain to read from the provider.
        for i in 0..10 {
            let name = format!("spaces/AAA/messages/admitted-{i}");
            let reference = json!({
                "type":"MESSAGE", "space":{"name":"spaces/AAA"}, "message":{"name":name},
                "route_revision":stamp
            });
            let key = event_key(&reference);
            assert_eq!(
                h.inbox
                    .persist(&stream, &key, &reference.to_string())
                    .unwrap(),
                Admission::Inserted
            );
            assert!(
                h.inbox
                    .transition(&stream, &key, "pending", "queued")
                    .unwrap()
            );
            if i % 2 == 0 {
                assert!(
                    h.inbox
                        .transition(&stream, &key, "queued", "running")
                        .unwrap()
                );
            }
        }
        assert!(h.inbox.pending(&stream).unwrap().is_empty());
        let snapshot = || {
            let conn = rusqlite::Connection::open_with_flags(
                h.home.path().join("googlechat_inbox.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let mut statement = conn.prepare(
                "SELECT event_key,status,payload,received_at FROM notifications WHERE stream=?1 ORDER BY event_key"
            ).unwrap();
            statement
                .query_map([&stream], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let original = snapshot();
        assert_eq!(original.len(), 10);
        for status in ["queued", "running"] {
            assert_eq!(original.iter().filter(|row| row.1 == status).count(), 5);
        }

        let event = json!({
            "type":"MESSAGE", "space":{"name":"spaces/AAA"},
            "message":{"name":"spaces/AAA/messages/BBB"}
        });
        let mut reference = notification_reference(&event).unwrap();
        reference["route_revision"] = json!(stamp);
        let key = event_key(&reference);
        assert_eq!(
            h.inbox
                .persist(&stream, &key, &reference.to_string())
                .unwrap(),
            Admission::Full
        );
        assert!(!h.inbox.contains(&stream, &key).unwrap());
        *h.fake.delivery.lock().unwrap() = vec![delivery("local-capacity-check", &event)];
        let mut turns = e2e_seam::arm_waiting(h.home.path());
        let models = crate::model_call_probe::calls();
        let workers = h.state.ctx.googlechat_queue.active();
        assert_eq!(workers, 0);
        let before = h
            .state
            .ctx
            .session_manager
            .list_sessions(None, 20)
            .await
            .unwrap()
            .len();
        assert_eq!(before, 0);

        let mut batch = VecDeque::new();
        tokio::time::timeout(Duration::from_secs(10), pull(&h, &mut batch))
            .await
            .expect("single local delivery completes")
            .unwrap();
        assert!(batch.is_empty());
        assert_eq!(
            acked(&h),
            vec![json!({"ackIds":["ack-local-capacity-check"]})]
        );
        assert_eq!(
            snapshot(),
            original,
            "active rows and references must not change"
        );
        assert!(!h.inbox.contains(&stream, &key).unwrap());
        assert_eq!(h.state.ctx.googlechat_queue.active(), workers);
        assert_eq!(crate::model_call_probe::calls(), models);
        assert!(matches!(
            turns.entered.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(
            h.state
                .ctx
                .session_manager
                .list_sessions(None, 20)
                .await
                .unwrap()
                .len(),
            before
        );
        assert!(h.inbox.stale_placeholders(i64::MAX).unwrap().is_empty());

        let calls = h.fake.calls.lock().unwrap();
        let readbacks: Vec<_> = calls
            .iter()
            .filter(|(method, path, _)| {
                *method == Method::GET && path.starts_with("/spaces/AAA/messages/")
            })
            .collect();
        assert_eq!(
            readbacks.len(),
            1,
            "only the incoming resource is read back"
        );
        assert_eq!(readbacks[0].1, "/spaces/AAA/messages/BBB");
        assert!(
            !calls
                .iter()
                .any(|(method, path, _)| *method != Method::GET && path.starts_with("/spaces/")),
            "no Chat reply or placeholder"
        );
    }

    #[tokio::test]
    async fn full_queue_acks_and_drops_without_later_turn() {
        let h = harness().await;
        bind_api_sender(&h);
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        let group = json!([Value::Null,"spaces/AAA"]).to_string();
        let (release, blocked) = tokio::sync::oneshot::channel();
        let (done, finished) = tokio::sync::oneshot::channel();
        h.state.ctx.googlechat_queue.submit_in(&group, "blocker", async move { let _ = blocked.await; let _ = done.send(()); }).unwrap();
        let mut batch = VecDeque::new();
        pull(&h, &mut batch).await.unwrap();
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-one"]})]);
        assert!(h.inbox.pending(&stream(&h.state, &h.config)).unwrap().is_empty());
        release.send(()).unwrap(); finished.await.unwrap();
        *h.fake.delivery.lock().unwrap() = vec![delivery("overload-replay", &notification())];
        pull(&h, &mut batch).await.unwrap();
        assert!(waiting.entered.try_recv().is_err());
        // The overload notice is spawned asynchronously; wait for that one
        // send, while retaining the assertion that no model turn ran.
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if h.fake.calls.lock().unwrap().iter().any(|(method, path, _)|
                    *method == Method::POST && path == "/spaces/AAA/messages") { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let calls = h.fake.calls.lock().unwrap();
        let messages: Vec<_> = calls.iter().filter(|(_, path, _)| path == "/spaces/AAA/messages").collect();
        assert_eq!(messages.len(), 1, "only the rate-limited overload notice is sent");
        assert_eq!(messages[0].0, Method::POST);
        assert_eq!(messages[0].2["text"], "目前排隊中的訊息太多，這則訊息沒有受理，請稍後再傳一次。");
        assert!(waiting.entered.try_recv().is_err());
    }

    #[tokio::test]
    async fn queued_reference_after_restart_reaches_real_processing_once() {
        let mut h = harness().await;
        bind_api_sender(&h);
        let mut reference = notification_reference(&notification()).unwrap();
        let verified = authoritative_event(&h.state.creds, &reference, std::future::ready(true)).await.unwrap().unwrap();
        let conversation = crate::googlechat::resolve_conversation(&h.state, &verified).await.unwrap();
        let route = crate::googlechat::admit_message(&h.state, &verified, &conversation).await.unwrap();
        reference["route_revision"] = json!(route.stamp());
        let key = event_key(&reference);
        let stream = stream(&h.state, &h.config);
        h.inbox.persist(&stream, &key, &reference.to_string()).unwrap();
        h.inbox.transition(&stream, &key, "pending", "queued").unwrap();
        let other = tempfile::tempdir().unwrap();
        h.inbox = Inbox::shared(other.path()).unwrap();
        h.inbox = Inbox::shared(h.home.path()).unwrap();
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        drain(&h.state, &h.config, &h.inbox).await.unwrap();
        let turn = tokio::time::timeout(Duration::from_secs(10), waiting.entered.recv()).await.unwrap().unwrap();
        drain(&h.state, &h.config, &h.inbox).await.unwrap();
        assert!(waiting.entered.try_recv().is_err());
        turn.release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !h.inbox.transition(&stream, &key, "done", "done").unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        drain(&h.state, &h.config, &h.inbox).await.unwrap();
        assert!(waiting.entered.try_recv().is_err());
    }

    #[tokio::test]
    async fn rm246_googlechat_identity_rechecked_for_persisted_dm_before_dispatch() {
        use crate::googlechat_identity::test_support::link_google;
        use duduclaw_auth::{UserDb, UserRole};

        let h = harness().await;
        let home = h.home.path();
        let config_path = home.join("config.toml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            config_path,
            format!("{config}\n[google]\nchat_identity_from_account = true\n"),
        )
        .unwrap();

        let mut message = api_message();
        message["space"] = json!({
            "name": "spaces/AAA", "spaceType": "DIRECT_MESSAGE", "singleUserBotDm": true,
        });
        *h.fake.message.lock().unwrap() = message;
        let notice = json!({
            "type": "MESSAGE", "space": {"name": "spaces/AAA"},
            "message": {"name": "spaces/AAA/messages/BBB"},
        });
        let session = "googlechat:spaces/AAA";
        chat::install_googlechat_routes(home, &[(h.state.creds.client_email(), session, "dudu")]);
        let db = UserDb::new(&home.join("users.db")).unwrap();
        let member = db
            .find_verified_user_id_by_channel("googlechat", "users/42")
            .unwrap()
            .unwrap();
        let other = db
            .create_user(
                "other-chat@example.test",
                "Other member",
                "Synthetic-234567",
                UserRole::Employee,
            )
            .unwrap()
            .id;
        link_google(home, &[(&member, "42", "connected")]);
        let event = authoritative_event(&h.state.creds, &notice, std::future::ready(true)).await.unwrap().unwrap();
        let conversation = crate::googlechat::resolve_conversation(&h.state, &event)
            .await
            .unwrap();
        assert!(conversation.is_dm());
        assert_eq!(conversation.session_key(), session);
        let route = crate::googlechat::admit_message(&h.state, &event, &conversation)
            .await
            .unwrap();
        let mut reference = notification_reference(&notice).unwrap();
        reference["route_revision"] = json!(route.stamp());
        let key = event_key(&reference);
        let stream = stream(&h.state, &h.config);
        assert!(matches!(
            crate::channel_routes::publish_if_current(home, &route, || {
                h.inbox.persist(&stream, &key, &reference.to_string())
            })
            .unwrap(),
            Some(Admission::Inserted)
        ));

        // The previously admitted reference is now stale by identity, without
        // changing its route stamp or revoking its manual binding.
        link_google(home, &[(&other, "42", "connected")]);
        assert!(!route.current(&h.state.ctx).await);
        duduclaw_core::gateway_instance::acquire(home).unwrap();
        let mut waiting = e2e_seam::arm_waiting(home);
        tokio::time::timeout(
            Duration::from_secs(10),
            drain(&h.state, &h.config, &h.inbox),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!h.inbox.contains(&stream, &key).unwrap());
        *h.fake.delivery.lock().unwrap() = vec![delivery("conflict-before-pull", &notice)];
        tokio::time::timeout(Duration::from_secs(10), pull(&h, &mut VecDeque::new()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            acked(&h),
            vec![json!({"ackIds":["ack-conflict-before-pull"]})]
        );
        assert!(!h.inbox.contains(&stream, &key).unwrap());
        assert!(waiting.entered.try_recv().is_err());
        assert!(
            h.state
                .ctx
                .session_manager
                .list_sessions(None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(h.fake.calls.lock().unwrap().iter().all(|(_, path, _)| {
            path != "/spaces/AAA/messages" && !path.contains("/attachments/")
        }));
    }

    #[tokio::test]
    async fn committed_reference_recovers_but_uncertain_replay_with_new_id_is_dropped() {
        let mut h = harness().await;
        bind_api_sender(&h);
        let key = event_key(&notification_reference(&notification()).unwrap());
        let stream = stream(&h.state, &h.config);
        h.inbox.persist(&stream, &key, &notification_reference(&notification()).unwrap().to_string()).unwrap();
        h.inbox.transition(&stream, &key, "pending", "queued").unwrap();
        // Drop the shared connection to simulate a process restart before dispatch.
        let other = tempfile::tempdir().unwrap();
        h.inbox = Inbox::shared(other.path()).unwrap();
        h.inbox = Inbox::shared(h.home.path()).unwrap();
        assert_eq!(h.inbox.pending(&stream).unwrap().len(), 1);
        h.inbox.transition(&stream, &key, "pending", "running").unwrap();
        h.inbox = Inbox::shared(other.path()).unwrap();
        h.inbox = Inbox::shared(h.home.path()).unwrap();
        assert!(h.inbox.diagnostic(&stream).unwrap().is_some());
        let mut waiting = e2e_seam::arm_waiting(h.home.path());
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        h.inbox.insert_placeholder(&crate::googlechat_inbox::PendingPlaceholder {
            message_name: format!("spaces/AAA/messages/client-{}", "a".repeat(32)), space: "spaces/AAA".into(),
            app_agent: None, app_email: h.state.creds.client_email().into(), employee_id: "dudu".into(),
            session_id: "googlechat:spaces/AAA".into(), thread_name: None,
            created_at: chrono::Utc::now().timestamp() - 10, state: "pending".into(),
        }).unwrap();
        crate::googlechat_recovery::startup(h.home.path()).await;
        assert!(h.inbox.stale_placeholders(chrono::Utc::now().timestamp()).unwrap().is_empty());
        assert_eq!(h.fake.calls.lock().unwrap().iter().filter(|(method, _, _)| *method == Method::PATCH).count(), 1);
        *h.fake.delivery.lock().unwrap() = vec![delivery("new-uncertain-id", &notification())];
        pull(&h, &mut VecDeque::new()).await.unwrap();
        assert_eq!(acked(&h), vec![json!({"ackIds":["ack-new-uncertain-id"]})]);
        assert!(waiting.entered.try_recv().is_err());
        assert!(h.fake.calls.lock().unwrap().iter().all(|(method, _, _)| *method != Method::GET));
    }

    #[tokio::test]
    async fn connection_switch_and_invalid_config_fail_closed() {
        let h = harness().await;
        duduclaw_core::gateway_instance::acquire(h.home.path()).unwrap();
        let path = h.home.path().join("config.toml");
        let raw = tokio::fs::read_to_string(&path).await.unwrap();
        tokio::fs::write(&path, raw.replace("googlechat_connection = \"pubsub\"", "googlechat_connection = \"http\"")).await.unwrap();
        pull(&h, &mut VecDeque::new()).await.unwrap();
        assert!(h.fake.calls.lock().unwrap().is_empty());
        for raw in ["not toml", "[channels]\ngooglechat_connection = true", "[channels]\ngooglechat_connection = 'invalid'", "[channels]\ngooglechat_unknown = true", "[channels]\ngooglechat_pubsub_subscription = true", "[channels]\ngooglechat_pubsub_subscription = 'projects/test-project/subscriptions/chat-events'"] {
            tokio::fs::write(&path, raw).await.unwrap();
            assert!(!shared_http_enabled(h.home.path()).await);
        }
        tokio::fs::write(&path, "[channels]\n").await.unwrap();
        assert!(shared_http_enabled(h.home.path()).await);
    }
}
