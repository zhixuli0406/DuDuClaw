//! Discord Bot integration with Gateway WebSocket.
//!
//! Full-featured Discord experience:
//! - Gateway WebSocket for MESSAGE_CREATE, INTERACTION_CREATE events
//! - Slash Commands (/ask, /status, /config, /session, /agent)
//! - Embed replies with DuDuClaw branding
//! - Auto-thread creation for conversations
//! - Per-guild settings (mention_only, channel whitelist, auto_thread)
//! - Message splitting for 2000 char Discord limit
//! - Typing indicator during AI processing

use std::path::Path;
use std::sync::Arc;
use crate::isolation_http::LiveRequest;
use std::sync::atomic::{AtomicU64, Ordering};

use duduclaw_core::truncate_bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};

use crate::channel_format::{self, split_text};
use crate::channel_reply::{
    ReplyContext, build_guarded_reply_for_agent, build_guarded_reply_with_session,
    set_channel_connected,
};
use crate::channel_settings::keys;

const DISCORD_API: &str = "https://discord.com/api/v10";

#[path = "discord/agent_selection.rs"]
mod agent_selection;
#[cfg(test)]
#[path = "discord/routing_test_transport.rs"]
mod routing_test_transport;
#[cfg(test)]
#[path = "discord/routing_tests.rs"]
mod routing_tests;
#[cfg(test)]
#[path = "discord/slash_gate_tests.rs"]
mod slash_gate_tests;

#[cfg(test)]
pub(crate) fn test_sender_url(token: &str, original: &str) -> String {
    let scoped = routing_test_transport::sender_url(token, original);
    crate::test_channel_provider::url(token, &scoped)
}

// ── Discord API types ───────────────────────────────────────

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DiscordUser {
    username: Option<String>,
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GatewayInfo {
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GatewayPayload {
    op: u8,
    d: Option<Value>,
    s: Option<u64>,
    t: Option<String>,
}

#[derive(Debug, Serialize)]
struct GatewayIdentify {
    op: u8,
    d: IdentifyData,
}

#[derive(Debug, Serialize)]
struct IdentifyData {
    token: String,
    intents: u64,
    properties: IdentifyProperties,
}

#[derive(Debug, Serialize)]
struct IdentifyProperties {
    os: String,
    browser: String,
    device: String,
}

#[derive(Debug, Serialize)]
struct GatewayResume {
    op: u8,
    d: ResumeData,
}

#[derive(Debug, Serialize)]
struct ResumeData {
    token: String,
    session_id: String,
    seq: u64,
}

// Discord Gateway intents
const INTENT_GUILDS: u64 = 1 << 0;
const INTENT_GUILD_MESSAGES: u64 = 1 << 9;
const INTENT_GUILD_MESSAGE_TYPING: u64 = 1 << 11;
const INTENT_DIRECT_MESSAGES: u64 = 1 << 12;
const INTENT_MESSAGE_CONTENT: u64 = 1 << 15;

/// RAII guard that stops the typing indicator on drop (including panic paths).
struct TypingGuard {
    flag: Arc<std::sync::atomic::AtomicBool>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TypingGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
        self.handle.abort();
    }
}

/// Combined intents for full Discord experience.
const BOT_INTENTS: u64 = INTENT_GUILDS
    | INTENT_GUILD_MESSAGES
    | INTENT_GUILD_MESSAGE_TYPING
    | INTENT_DIRECT_MESSAGES
    | INTENT_MESSAGE_CONTENT;

// ── Slash command definitions ───────────────────────────────

fn slash_command_definitions() -> Vec<Value> {
    let product = crate::distributor_brand::product_name();
    vec![
        json!({
            "name": "ask",
            "description": format!("Ask {product} AI a question"),
            "type": 1,
            "options": [{
                "name": "prompt",
                "description": "Your question or prompt",
                "type": 3,
                "required": true
            }]
        }),
        json!({
            "name": "status",
            "description": format!("Show {product} bot status"),
            "type": 1
        }),
        json!({
            "name": "config",
            "description": format!("Configure {product} settings for this server"),
            "type": 1,
            "default_member_permissions": "32", // MANAGE_GUILD
            "options": [
                {
                    "name": "mention_only",
                    "description": "Only respond when @mentioned",
                    "type": 1, // SUB_COMMAND
                    "options": [{
                        "name": "enabled",
                        "description": "Enable or disable mention-only mode",
                        "type": 5, // BOOLEAN
                        "required": true
                    }]
                },
                {
                    "name": "auto_thread",
                    "description": "Auto-create threads for conversations",
                    "type": 1,
                    "options": [{
                        "name": "enabled",
                        "description": "Enable or disable auto-thread",
                        "type": 5,
                        "required": true
                    }]
                },
                {
                    "name": "show",
                    "description": "Show current settings",
                    "type": 1
                }
            ]
        }),
        json!({
            "name": "session",
            "description": "Manage conversation session",
            "type": 1,
            "options": [
                {
                    "name": "info",
                    "description": "Show current session info",
                    "type": 1
                },
                {
                    "name": "reset",
                    "description": "Clear current session",
                    "type": 1
                }
            ]
        }),
        json!({
            "name": "agent",
            "description": "Save the server AI preference without changing conversation routes",
            "type": 1,
            "options": [{
                "name": "name",
                "description": "Allowed AI employee to save as the server preference",
                "type": 3,
                "required": true
            }]
        }),
    ]
}

// ── Public API ──────────────────────────────────────────────

/// Start the Discord bot with Gateway WebSocket for receiving messages.
///
/// Returns a JoinHandle for the background task, or None if not configured.
pub async fn start_discord_bot(
    home_dir: &Path,
    ctx: Arc<ReplyContext>,
) -> Option<tokio::task::JoinHandle<()>> {
    let token = read_discord_token(home_dir).await?;
    if token.is_empty() {
        return None;
    }

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .ok()?;

    let channel_status = ctx.channel_status.clone();
    let event_tx = ctx.event_tx.clone();

    // Verify token + get bot user info
    let bot_id = match http
        .get(format!("{DISCORD_API}/users/@me"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(data) = resp.json::<Value>().await {
                let name = data["username"].as_str().unwrap_or("unknown");
                let id = data["id"].as_str().unwrap_or("").to_string();
                info!("🎮 Discord bot connected: {name} ({id})");
                id
            } else {
                String::new()
            }
        }
        Ok(resp) => {
            let msg = format!("token invalid (HTTP {})", resp.status());
            warn!("Discord bot {msg}");
            set_channel_connected(
                &channel_status,
                "discord",
                false,
                Some(msg),
                Some(&event_tx),
            )
            .await;
            return None;
        }
        Err(e) => {
            warn!("Discord connection failed: {e}");
            set_channel_connected(
                &channel_status,
                "discord",
                false,
                Some(e.to_string()),
                Some(&event_tx),
            )
            .await;
            return None;
        }
    };

    // Get application ID via /applications/@me (authoritative source)
    let app_id = match http
        .get(format!("{DISCORD_API}/applications/@me"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(data) = resp.json::<Value>().await {
                data["id"].as_str().unwrap_or("").to_string()
            } else {
                bot_id.clone() // Fallback
            }
        }
        _ => {
            info!("Discord: /applications/@me unavailable, using bot_id as app_id fallback");
            bot_id.clone()
        }
    };

    // Register global slash commands
    register_slash_commands(&http, &token, &app_id).await;

    // Get Gateway URL
    let gateway_url = match http
        .get(format!("{DISCORD_API}/gateway/bot"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) => {
            if let Ok(info) = resp.json::<GatewayInfo>().await {
                info.url
                    .unwrap_or_else(|| "wss://gateway.discord.gg".to_string())
            } else {
                "wss://gateway.discord.gg".to_string()
            }
        }
        Err(_) => "wss://gateway.discord.gg".to_string(),
    };

    let gateway_url = format!("{gateway_url}/?v=10&encoding=json");
    info!("   Discord Gateway: {gateway_url}");
    info!("   ⚠ 請確認 Discord Developer Portal 已啟用 MESSAGE CONTENT Intent");

    let handle = tokio::spawn(async move {
        gateway_loop(
            token,
            bot_id,
            app_id,
            gateway_url,
            http,
            ctx,
            "discord".to_string(),
            None,
        )
        .await;
    });

    Some(handle)
}

/// Start multiple Discord bots: one global (from config.toml) plus per-agent bots.
///
/// Returns a Vec of (label, JoinHandle) where label is "discord" for the global
/// bot and "discord:{agent_name}" for per-agent bots.
/// Deduplicates by token value — if an agent token matches the global token, it
/// is skipped (the global bot already covers it).
pub async fn start_discord_bots(
    home_dir: &Path,
    ctx: Arc<ReplyContext>,
) -> Vec<(String, tokio::task::JoinHandle<()>)> {
    let mut results: Vec<(String, tokio::task::JoinHandle<()>)> = Vec::new();
    let mut seen_tokens: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Loaded once for the whole bot-start pass (WP-6C) — every per-agent
    // resolve below shares it rather than re-reading config.toml per agent.
    let sm_cfg =
        duduclaw_security::secret_manager::SecretManagerConfig::load_from_home(home_dir).await;

    // Collect per-agent tokens first so we know whether the global token is
    // the only path or a legacy fallback — this lets us demote a 401 on the
    // global token to info-level when per-agent bots will cover Discord anyway.
    let agent_tokens: Vec<(String, String)> = {
        let reg = ctx.registry.read().await;
        let mut tokens = Vec::new();
        for agent in reg.list() {
            if let Some(channels) = &agent.config.channels {
                if let Some(discord) = &channels.discord {
                    // WP-H1: this used to be a hand-inlined 4th copy of
                    // `resolve_agent_token`'s enc-then-plaintext logic — with
                    // its own empty-string dance and no `secret://` support, so
                    // a reference here was passed to Discord as the bot token.
                    if let Some(token) = crate::config_crypto::resolve_agent_token(
                        &discord.bot_token_enc,
                        &discord.bot_token,
                        home_dir,
                        &sm_cfg,
                    )
                    .await
                    {
                        tokens.push((agent.config.agent.name.clone(), token.expose_owned()));
                    }
                }
            }
        }
        tokens
    };
    let has_agent_tokens = !agent_tokens.is_empty();

    // 1. Global bot from config.toml (legacy when per-agent tokens exist).
    //    The Discord Gateway only allows one active session per token, and the
    //    generic global bot routes via `default_agent` — so when an agent
    //    already binds this token we skip the global bot to avoid a second
    //    session fighting for it and to keep replies attributed to the right
    //    agent (no identity mixing). The per-agent bot is authoritative.
    if let Some(token) = read_discord_token(home_dir).await {
        if !token.is_empty() {
            if let Some(owner) = crate::channel_reply::find_global_token_owner(
                &token,
                agent_tokens.iter().map(|(n, t)| (n.as_str(), t.as_str())),
            ) {
                warn!(
                    "Discord global token is also bound to agent '{owner}' — \
                     skipping the global bot to avoid a duplicate Gateway \
                     session and identity mixing; the per-agent bot is authoritative"
                );
            } else {
                seen_tokens.insert(token.clone());
                if let Some(handle) = spawn_discord_bot(
                    token,
                    "discord".to_string(),
                    None,
                    ctx.clone(),
                    home_dir,
                    has_agent_tokens,
                )
                .await
                {
                    results.push(("discord".to_string(), handle));
                }
            }
        }
    }

    // 2. Per-agent bots from agent configs
    for (agent_name, token) in agent_tokens {
        if seen_tokens.contains(&token) {
            info!(
                "Discord bot for agent '{agent_name}' shares an already-claimed token — skipping duplicate"
            );
            continue;
        }
        seen_tokens.insert(token.clone());
        let label = format!("discord:{agent_name}");
        if let Some(handle) = spawn_discord_bot(
            token,
            label.clone(),
            Some(agent_name),
            ctx.clone(),
            home_dir,
            false, // per-agent path is authoritative; any 401 here is a real problem
        )
        .await
        {
            results.push((label, handle));
        }
    }

    results
}

/// Spawn a single Discord bot connection (shared by global and per-agent paths).
///
/// `quiet_on_auth_failure`: when true, a 401/403 on token validation is
/// logged at info level (e.g. the global `config.toml` token is stale but
/// per-agent tokens will cover Discord connectivity). When false, the same
/// failure is escalated to warn.
async fn spawn_discord_bot(
    token: String,
    label: String,
    agent_name: Option<String>,
    ctx: Arc<ReplyContext>,
    home_dir: &Path,
    quiet_on_auth_failure: bool,
) -> Option<tokio::task::JoinHandle<()>> {
    // F6h (H5, A11): in protected mode an employee's own bot needs a live
    // lifecycle and an active channel route; unchanged otherwise.
    if let Some(agent) = &agent_name {
        if !crate::isolation_label_stores::channel_bot_allowed(home_dir, agent, "discord").await {
            warn!(agent = %agent, "per-agent Discord bot not started: no live protected lifecycle or channel route");
            crate::isolation_label_bots::refused(home_dir, "discord", agent);
            return None;
        }
    }
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .ok()?;

    let channel_status = ctx.channel_status.clone();
    let event_tx = ctx.event_tx.clone();

    // Verify token + get bot user info
    let bot_id = match http
        .get(format!("{DISCORD_API}/users/@me"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(data) = resp.json::<Value>().await {
                let name = data["username"].as_str().unwrap_or("unknown");
                let id = data["id"].as_str().unwrap_or("").to_string();
                info!("🎮 Discord bot [{label}] connected: {name} ({id})");
                id
            } else {
                return None;
            }
        }
        Ok(resp) => {
            let status = resp.status();
            if quiet_on_auth_failure
                && (status == reqwest::StatusCode::UNAUTHORIZED
                    || status == reqwest::StatusCode::FORBIDDEN)
            {
                info!(
                    "Discord bot [{label}] token stale (HTTP {status}) — skipping; per-agent tokens will handle connectivity"
                );
            } else {
                warn!("Discord bot [{label}] token invalid (HTTP {status})");
            }
            set_channel_connected(
                &channel_status,
                &label,
                false,
                Some("token invalid".into()),
                Some(&event_tx),
            )
            .await;
            return None;
        }
        Err(e) => {
            warn!("Discord [{label}] connection failed: {e}");
            set_channel_connected(
                &channel_status,
                &label,
                false,
                Some(e.to_string()),
                Some(&event_tx),
            )
            .await;
            return None;
        }
    };

    // Get application ID
    let app_id = match http
        .get(format!("{DISCORD_API}/applications/@me"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(data) = resp.json::<Value>().await {
                data["id"].as_str().unwrap_or("").to_string()
            } else {
                bot_id.clone()
            }
        }
        _ => bot_id.clone(),
    };

    // Only register slash commands for the global bot
    if agent_name.is_none() {
        register_slash_commands(&http, &token, &app_id).await;
    }

    let gateway_url = match http
        .get(format!("{DISCORD_API}/gateway/bot"))
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) => {
            if let Ok(info) = resp.json::<GatewayInfo>().await {
                info.url
                    .unwrap_or_else(|| "wss://gateway.discord.gg".to_string())
            } else {
                "wss://gateway.discord.gg".to_string()
            }
        }
        Err(_) => "wss://gateway.discord.gg".to_string(),
    };

    let gateway_url = format!("{gateway_url}/?v=10&encoding=json");
    info!("   Discord [{label}] Gateway: {gateway_url}");

    let agent = agent_name.clone();
    // F6fb item 9: message handlers and their helper tasks are tracked in the
    // bot's scope and stop with it.
    let scope = crate::isolation_label_bots::BotScope::new();
    let handle = tokio::spawn(crate::isolation_label_bots::scoped(scope.clone(), async move {
        gateway_loop(
            token,
            bot_id,
            app_id,
            gateway_url,
            http,
            ctx,
            label,
            agent_name,
        )
        .await;
    }));
    // F6h (H5): a per-agent bot is registered so a tombstone can stop it.
    if let Some(agent) = agent {
        if !crate::isolation_label_bots::admit(home_dir, "discord", &agent, handle.abort_handle(), scope).await {
            warn!(agent = %agent, "per-agent Discord bot stopped: the employee is no longer live");
            return None;
        }
    }

    Some(handle)
}

/// Register global slash commands with Discord.
async fn register_slash_commands(http: &reqwest::Client, token: &str, app_id: &str) {
    if app_id.is_empty() {
        warn!("Discord: cannot register slash commands — app_id unknown");
        return;
    }

    let commands = slash_command_definitions();
    let url = format!("{DISCORD_API}/applications/{app_id}/commands");

    match http
        .put(&url)
        .header("Authorization", format!("Bot {token}"))
        .json(&commands)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            info!("Discord: registered {} slash commands", commands.len());
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            warn!(
                "Discord: slash command registration failed ({status}): {}",
                truncate_bytes(&duduclaw_security::credential_detect::mask(&body), 200)
            );
        }
        Err(e) => {
            warn!("Discord: slash command registration error: {e}");
        }
    }
}

// ── Gateway loop ────────────────────────────────────────────

// Handler concurrency: `channel_decision_route::DISCORD_PERMITS` — 10 permits
// for ordinary work as before, plus a separate small pool for decision
// messages and decision buttons so busy replies cannot starve a confirmation
// (F4, review M3).

/// Compute the wait time for a token-check 429 fallback (when Discord doesn't
/// send a `Retry-After` header). Streak `0` is treated as `1` so the first
/// backoff is 60s rather than 0s. Sequence is 60 → 120 → 240 → 480 → 900,
/// capped at 15 min to avoid pathological waits.
///
/// Extracted as a pure function so the table-driven test below can lock the
/// progression in place — the previous flat 60s loop went unnoticed for so
/// long because there was no test pinning the backoff schedule.
fn token_check_backoff_secs(streak: u32) -> u64 {
    const CAP: u64 = 900;
    let n = streak.max(1) - 1; // streak 1 → 60·2^0 = 60
    let base = 60u64.checked_shl(n).unwrap_or(CAP);
    base.min(CAP)
}

/// 24h sliding-window threshold for invalid-session storms (#4.2).
///
/// Five op-9 invalid sessions inside one day usually indicates a
/// non-transient problem — Discord-side outage, repeated session resets
/// from a guild-level issue, or a token quietly invalidated. Once we hit
/// this many, we emit a `discord_invalid_session_storm` security audit
/// event so it surfaces in the dashboard's reliability page.
pub(crate) const INVALID_SESSION_WINDOW_HOURS: i64 = 24;
pub(crate) const INVALID_SESSION_ALERT_THRESHOLD: usize = 5;

/// Compute the reconnect delay for an invalid-session event with jitter.
///
/// Discord docs require 1–5 s, with jitter encouraged so a million bots
/// reconnecting at once don't synchronise. Extracted as a pure function
/// so we can unit-test the bounds without booting a websocket; the
/// `nanos_seed` argument lets the test pin the deterministic output.
pub(crate) fn invalid_session_jitter_ms(nanos_seed: u32) -> u64 {
    // 1000-5000 ms range — Discord's spec.
    1000 + ((nanos_seed % 4000) as u64)
}

async fn gateway_loop(
    token: String,
    bot_id: String,
    app_id: String,
    gateway_url: String,
    http: reqwest::Client,
    ctx: Arc<ReplyContext>,
    label: String,
    agent_name: Option<String>,
) {
    let channel_status = ctx.channel_status.clone();
    let event_tx = ctx.event_tx.clone();
    let mut consecutive_failures: u32 = 0;
    const MAX_FAILURES: u32 = 10;

    // Token-check 429 retry tracking — separate from `consecutive_failures`,
    // which counts gateway connection attempts. Without an independent counter,
    // the rate-limit branch did `continue` without incrementing anything, so
    // 22 consecutive 60s waits could accumulate (observed 2026-05-08 20:27).
    // Cap retries before giving up; back off exponentially with a sane ceiling.
    let mut token_check_rate_limited_streak: u32 = 0;
    const MAX_TOKEN_CHECK_RETRIES: u32 = 5;

    // 24-hour sliding window of op-9 "invalid session" timestamps (#4.2).
    // 4 invalid sessions in 24h was observed on 2026-05-09 — borderline
    // tolerable but a 5+ count means something upstream is broken. We
    // keep the timestamps locally (no DB write per event) and emit a
    // single security audit alert when the threshold trips, then reset
    // the window so we don't spam alerts every subsequent event.
    let mut invalid_session_history: std::collections::VecDeque<chrono::DateTime<chrono::Utc>> =
        std::collections::VecDeque::new();

    // Persistent session state across reconnects — required for Gateway RESUME (op 6).
    // Without these, every reconnect IDENTIFYs anew and Discord drops every event
    // buffered during the disconnect window. See Discord Gateway docs §"Resuming".
    let session_seq = Arc::new(AtomicU64::new(u64::MAX));
    let mut session_id: Option<String> = None;
    let mut resume_gateway_url: Option<String> = None;

    loop {
        // Exponential backoff: 5s, 10s, 20s, ... capped at 60s.
        // Cap was 300s — too long for an interactive bot; if we genuinely
        // can't reconnect after 60s the underlying issue won't fix itself
        // by waiting longer.
        if consecutive_failures > 0 {
            let backoff = std::cmp::min(5u64 << consecutive_failures.min(4), 60);
            warn!(
                "Discord [{label}] reconnecting in {backoff}s (attempt {consecutive_failures}/{MAX_FAILURES})"
            );
            tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        }

        // Re-verify token before reconnecting to avoid hammering Discord
        if consecutive_failures >= 2 {
            match http
                .get(format!("{DISCORD_API}/users/@me"))
                .header("Authorization", format!("Bot {token}"))
                .send()
                .await
            {
                Ok(resp) if resp.status() == reqwest::StatusCode::UNAUTHORIZED => {
                    error!("Discord [{label}] token is invalid (401), stopping bot");
                    set_channel_connected(
                        &channel_status,
                        &label,
                        false,
                        Some("token invalid — update via Dashboard".into()),
                        Some(&event_tx),
                    )
                    .await;
                    return;
                }
                Ok(resp) if resp.status().as_u16() == 429 => {
                    // Honor Retry-After (header value is seconds, optionally float
                    // per Discord; round up to whole seconds). Fall back to
                    // exponential 60→120→240→480→900 keyed on the streak length.
                    let header_secs = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<f64>().ok())
                        .map(|f| f.ceil() as u64);

                    token_check_rate_limited_streak += 1;
                    if token_check_rate_limited_streak >= MAX_TOKEN_CHECK_RETRIES {
                        error!(
                            "Discord [{label}] token-check rate-limited {token_check_rate_limited_streak}x — \
                             abandoning bot to avoid hammering Discord",
                        );
                        set_channel_connected(
                            &channel_status,
                            &label,
                            false,
                            Some("rate-limited; bot stopped — try again later".into()),
                            Some(&event_tx),
                        )
                        .await;
                        return;
                    }

                    let backoff = header_secs.unwrap_or_else(|| {
                        token_check_backoff_secs(token_check_rate_limited_streak)
                    });
                    warn!(
                        "Discord [{label}] rate limited during token check (streak \
                         {token_check_rate_limited_streak}/{MAX_TOKEN_CHECK_RETRIES}), \
                         waiting {backoff}s (retry-after header: {header_secs:?})",
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
                    continue;
                }
                Err(_) => {
                    // network error, proceed to try gateway anyway
                    token_check_rate_limited_streak = 0;
                }
                _ => {
                    // token ok
                    token_check_rate_limited_streak = 0;
                }
            }
        }

        if consecutive_failures >= MAX_FAILURES {
            error!("Discord [{label}] {MAX_FAILURES} consecutive failures, stopping bot");
            set_channel_connected(
                &channel_status,
                &label,
                false,
                Some(format!(
                    "stopped after {MAX_FAILURES} failures — check token"
                )),
                Some(&event_tx),
            )
            .await;
            return;
        }

        // Use resume_gateway_url if available — Discord requires reconnects to
        // hit the URL provided in the original READY event for RESUME to work.
        let connect_url = match (&session_id, &resume_gateway_url) {
            (Some(_), Some(rurl)) => rurl.clone(),
            _ => gateway_url.clone(),
        };
        let attempting_resume = session_id.is_some();
        info!(
            "Discord [{label}] Gateway connecting (mode={})...",
            if attempting_resume {
                "RESUME"
            } else {
                "IDENTIFY"
            }
        );
        set_channel_connected(
            &channel_status,
            &label,
            false,
            Some("connecting".into()),
            Some(&event_tx),
        )
        .await;

        let ws = match tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio_tungstenite::connect_async(&connect_url),
        )
        .await
        {
            Ok(Ok((ws, resp))) => {
                info!(
                    "Discord Gateway WebSocket connected (HTTP {})",
                    resp.status()
                );
                ws
            }
            Ok(Err(e)) => {
                warn!("Discord [{label}] Gateway connection failed: {e}");
                set_channel_connected(
                    &channel_status,
                    &label,
                    false,
                    Some(e.to_string()),
                    Some(&event_tx),
                )
                .await;
                consecutive_failures += 1;
                continue;
            }
            Err(_) => {
                warn!("Discord [{label}] Gateway connection timeout (15s)");
                set_channel_connected(
                    &channel_status,
                    &label,
                    false,
                    Some("Connection timeout".into()),
                    Some(&event_tx),
                )
                .await;
                consecutive_failures += 1;
                continue;
            }
        };

        let (mut write, mut read) = ws.split();
        let mut heartbeat_interval_ms: u64 = 41250;
        // Track last heartbeat ACK to detect zombied connections.
        // Discord requires: if no ACK received within heartbeat_interval,
        // the client MUST close and reconnect.
        let mut last_heartbeat_ack = std::time::Instant::now();
        let mut awaiting_heartbeat_ack = false;
        let mut last_message_at = std::time::Instant::now();

        // Capacity 16 + try_send so heartbeat task can never block on a busy
        // receiver. Capacity 1 + send().await caused permanent deadlock when
        // select! consumed slowly: heartbeat task stuck awaiting send → no
        // future ticks → zombie detection never fires → silent stall.
        let (heartbeat_tx, mut heartbeat_rx) = tokio::sync::mpsc::channel::<()>(16);
        let heartbeat_handle: Arc<tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        // Tracks whether the current connection has been promoted to a usable
        // session (READY for new sessions, RESUMED for resumes). Used by the
        // outer `consecutive_failures += 1` to distinguish "broke before
        // session was ever live" from "broke after working for a while".
        let mut session_live = false;

        // Inner loop break signals.
        enum BreakReason {
            Recoverable,
            SessionInvalid, // clear session_id and reconnect
            Fatal,          // exit gateway_loop entirely
        }
        let break_reason: BreakReason = loop {
            tokio::select! {
                msg_opt = read.next() => {
                    last_message_at = std::time::Instant::now();
                    let msg = match msg_opt {
                        Some(Ok(Message::Text(text))) => text.to_string(),
                        Some(Ok(Message::Binary(bin))) => {
                            match String::from_utf8(bin.to_vec()) {
                                Ok(text) => text,
                                Err(_) => {
                                    warn!("Discord Gateway: received non-UTF8 binary frame ({} bytes)", bin.len());
                                    continue;
                                }
                            }
                        }
                        Some(Ok(Message::Ping(data))) => {
                            if let Err(e) = write.send(Message::Pong(data)).await {
                                warn!("Discord Gateway: failed to send pong: {e}");
                                break BreakReason::Recoverable;
                            }
                            continue;
                        }
                        Some(Ok(Message::Close(frame))) => {
                            let raw_code = frame.as_ref().map(|f| u16::from(f.code));
                            let reason = frame.as_ref().map(|f| f.reason.to_string()).unwrap_or_default();
                            warn!("Discord [{label}] Gateway closed (code: {raw_code:?}, reason: {reason})");
                            match raw_code {
                                // Fatal — do not retry
                                Some(4004) => {
                                    error!("Discord [{label}] authentication failed (4004), stopping");
                                    set_channel_connected(&channel_status, &label, false, Some("authentication failed — update token via Dashboard".into()), Some(&event_tx)).await;
                                    break BreakReason::Fatal;
                                }
                                Some(4014) => {
                                    error!("Discord [{label}] disallowed intents (4014), stopping");
                                    set_channel_connected(&channel_status, &label, false, Some("disallowed intents — enable MESSAGE CONTENT INTENT in Discord Developer Portal".into()), Some(&event_tx)).await;
                                    break BreakReason::Fatal;
                                }
                                Some(4013) => {
                                    error!("Discord [{label}] invalid intents (4013), stopping");
                                    set_channel_connected(&channel_status, &label, false, Some("invalid intents".into()), Some(&event_tx)).await;
                                    break BreakReason::Fatal;
                                }
                                // Session is no longer resumable — must IDENTIFY fresh.
                                // 4007 invalid seq, 4009 session timed out, 4003 not authenticated.
                                Some(4007) | Some(4009) | Some(4003) => {
                                    break BreakReason::SessionInvalid;
                                }
                                _ => break BreakReason::Recoverable,
                            }
                        }
                        Some(Err(e)) => { warn!("Discord Gateway error: {e}"); break BreakReason::Recoverable; }
                        None => break BreakReason::Recoverable,
                        _ => continue,
                    };

                    let payload: GatewayPayload = match serde_json::from_str(&msg) {
                        Ok(p) => p,
                        Err(e) => {
                            warn!("Discord Gateway: failed to parse payload: {e}");
                            continue;
                        }
                    };

                    if let Some(s) = payload.s {
                        session_seq.store(s, Ordering::Relaxed);
                    }

                    match payload.op {
                        // Hello — start heartbeating, then either RESUME or IDENTIFY
                        10 => {
                            if let Some(d) = &payload.d {
                                heartbeat_interval_ms = d
                                    .get("heartbeat_interval")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(41250);
                            }

                            let interval = std::time::Duration::from_millis(heartbeat_interval_ms);
                            let tx = heartbeat_tx.clone();
                            // F6fb item 9: every task of the bot stops with it.
                            let hb_handle = crate::isolation_label_bots::spawn_scoped(async move {
                                loop {
                                    tokio::time::sleep(interval).await;
                                    // try_send: drop ticks rather than block when receiver is slow.
                                    if tx.try_send(()).is_err() && tx.is_closed() {
                                        break;
                                    }
                                }
                            });

                            let mut guard = heartbeat_handle.lock().await;
                            // Abort previous heartbeat task to prevent leaking on duplicate op 10
                            if let Some(old) = guard.take() {
                                old.abort();
                            }
                            *guard = Some(hb_handle);
                            drop(guard);

                            // Send RESUME if we have a valid session, otherwise IDENTIFY.
                            let send_res = match (&session_id, session_seq.load(Ordering::Relaxed)) {
                                (Some(sid), seq) if seq != u64::MAX => {
                                    let resume = GatewayResume {
                                        op: 6,
                                        d: ResumeData {
                                            token: token.clone(),
                                            session_id: sid.clone(),
                                            seq,
                                        },
                                    };
                                    info!("Discord [{label}] sending RESUME (seq={seq})");
                                    let json_str = serde_json::to_string(&resume).unwrap_or_default();
                                    write.send(Message::Text(json_str.into())).await
                                }
                                _ => {
                                    let identify = GatewayIdentify {
                                        op: 2,
                                        d: IdentifyData {
                                            token: token.clone(),
                                            intents: BOT_INTENTS,
                                            properties: IdentifyProperties {
                                                os: "linux".to_string(),
                                                browser: "duduclaw".to_string(),
                                                device: "duduclaw".to_string(),
                                            },
                                        },
                                    };
                                    let json_str = serde_json::to_string(&identify).unwrap_or_default();
                                    write.send(Message::Text(json_str.into())).await
                                }
                            };
                            if send_res.is_err() {
                                break BreakReason::Recoverable;
                            }
                            info!("Discord Gateway handshake sent (heartbeat: {heartbeat_interval_ms}ms)");
                        }

                        // Heartbeat ACK — record timestamp for zombie detection
                        11 => {
                            last_heartbeat_ack = std::time::Instant::now();
                            awaiting_heartbeat_ack = false;
                        }

                        // Dispatch (events)
                        0 => {
                            if let Some(event_name) = &payload.t {
                                let event = event_name.as_str();
                                match event {
                                    "MESSAGE_CREATE" => {
                                        if let Some(d) = payload.d {
                                            let http = http.clone();
                                            let token = token.clone();
                                            let bot_id = bot_id.clone();
                                            let message_app_id=app_id.clone();
                                            let ctx = ctx.clone();
                                            let agent = agent_name.clone();
                                            // The handler takes its own permit: a
                                            // decision-shaped message only after the
                                            // sender passed the access check (F5-C).
                                            // F6fb item 9: tracked in the bot's scope.
                                            crate::isolation_label_bots::spawn_scoped(async move {
                                                handle_message_create(
                                                    &d, &bot_id, &http, &token, &ctx,
                                                    agent.as_deref(), &message_app_id
                                                )
                                                .await;
                                            });
                                        }
                                    }
                                    "INTERACTION_CREATE" => {
                                        if let Some(d) = payload.d {
                                            let http = http.clone();
                                            let token = token.clone();
                                            let bot_id = bot_id.clone();
                                            let app_id = app_id.clone();
                                            let ctx = ctx.clone();
                                            let agent = agent_name.clone();
                                            crate::isolation_label_bots::spawn_scoped(async move {
                                                // Decision lane only for a decision
                                                // button whose presser passed the access
                                                // check (F5-C, review F4-M1).
                                                let lane = discord_interaction_lane(&ctx, &app_id, &d).await;
                                                let _permit = crate::channel_decision_route::current_discord_permits()
                                                    .acquire(lane)
                                                    .await;
                                                handle_interaction(&d, &bot_id, &app_id, &http, &token, &ctx, agent.as_deref()).await;
                                            });
                                        }
                                    }
                                    "READY" => {
                                        // Capture session_id + resume_gateway_url for future RESUMEs.
                                        if let Some(d) = &payload.d {
                                            session_id = d.get("session_id")
                                                .and_then(|v| v.as_str())
                                                .map(|s| s.to_string());
                                            resume_gateway_url = d.get("resume_gateway_url")
                                                .and_then(|v| v.as_str())
                                                .map(|s| s.to_string());
                                        }
                                        info!(
                                            "Discord [{label}] Gateway READY (session_id={}, resume_url={})",
                                            session_id.as_deref().unwrap_or("?"),
                                            resume_gateway_url.is_some()
                                        );
                                        consecutive_failures = 0;
                                        session_live = true;
                                        set_channel_connected(&channel_status, &label, true, None, Some(&event_tx)).await;
                                    }
                                    "RESUMED" => {
                                        info!("Discord [{label}] Gateway RESUMED");
                                        consecutive_failures = 0;
                                        session_live = true;
                                        set_channel_connected(&channel_status, &label, true, None, Some(&event_tx)).await;
                                    }
                                    "GUILD_CREATE" => {
                                        if let Some(d) = &payload.d {
                                            let guild_name = d["name"].as_str().unwrap_or("unknown").to_string();
                                            let guild_id = d["id"].as_str().unwrap_or("").to_string();
                                            info!("Discord: joined guild '{guild_name}' ({guild_id})");
                                            if !guild_id.is_empty() {
                                                let ctx = ctx.clone();
                                                crate::isolation_label_bots::spawn_scoped(async move {
                                                    let settings = &ctx.channel_settings;
                                                    // Record the guild name for status reporting
                                                    // (upsert keeps renames fresh).
                                                    let _ = settings.set("discord", &guild_id, keys::GUILD_NAME, &guild_name).await;
                                                    // Seed defaults only when unset. mention_only is
                                                    // intentionally NOT seeded: its default differs
                                                    // between the global bot (false) and per-agent
                                                    // bots (true); a stored value would override both.
                                                    let existing = settings.get_all("discord", &guild_id).await;
                                                    if !existing.iter().any(|(k, _)| k == keys::AUTO_THREAD) {
                                                        let _ = settings.set("discord", &guild_id, keys::AUTO_THREAD, "true").await;
                                                    }
                                                });
                                            }
                                        }
                                    }
                                    // Thread lifecycle: close the mapped session when a
                                    // thread archives or is deleted, so a revived thread
                                    // starts a fresh conversation instead of dragging in
                                    // stale context.
                                    "THREAD_UPDATE" | "THREAD_DELETE" => {
                                        if let Some(d) = &payload.d {
                                            let thread_id = d["id"].as_str().unwrap_or("").to_string();
                                            let archived = event == "THREAD_DELETE"
                                                || d["thread_metadata"]["archived"].as_bool().unwrap_or(false);
                                            if archived && !thread_id.is_empty() {
                                                let ctx = ctx.clone();
                                                let reason = if event == "THREAD_DELETE" { "deleted" } else { "archived" };
                                                crate::isolation_label_bots::spawn_scoped(async move {
                                                    let session_id = format!("discord:thread:{thread_id}");
                                                    match ctx.session_manager.delete_session(&session_id).await {
                                                        Ok(()) => info!("Discord: thread {thread_id} {reason} — session closed"),
                                                        // Most threads never had a session; not an error.
                                                        Err(e) => debug!("Discord: thread {thread_id} {reason}, no session to close ({e})"),
                                                    }
                                                });
                                            }
                                        }
                                    }
                                    "THREAD_CREATE" => {
                                        debug!("Discord: thread created (session is created lazily on first message)");
                                    }
                                    _ => {
                                        debug!("Discord event: {event}");
                                    }
                                }
                            }
                        }

                        // Reconnect — Discord asks us to disconnect & RESUME on a new socket.
                        7 => {
                            info!("Discord [{label}] Gateway requested reconnect (op 7)");
                            break BreakReason::Recoverable;
                        }

                        // Invalid Session — d is a boolean: true = resumable, false = must re-IDENTIFY.
                        // Per Discord docs, wait 1-5s before reconnecting.
                        9 => {
                            let resumable = payload.d
                                .as_ref()
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);

                            // #4.2: track invalid sessions in a 24h sliding window;
                            // emit one consolidated security_audit event when the
                            // storm threshold trips so the dashboard surfaces it.
                            let now = chrono::Utc::now();
                            invalid_session_history.push_back(now);
                            // Trim entries outside the observation window so the
                            // VecDeque stays bounded under steady-state churn.
                            let cutoff = now - chrono::Duration::hours(INVALID_SESSION_WINDOW_HOURS);
                            while invalid_session_history
                                .front()
                                .is_some_and(|t| *t < cutoff)
                            {
                                invalid_session_history.pop_front();
                            }
                            let count_24h = invalid_session_history.len();

                            warn!(
                                count_24h,
                                "Discord [{label}] Gateway invalid session (resumable={resumable})"
                            );
                            set_channel_connected(&channel_status, &label, false, Some("invalid session".to_string()), Some(&event_tx)).await;

                            if count_24h >= INVALID_SESSION_ALERT_THRESHOLD {
                                let home = ctx.home_dir.clone();
                                let label_for_audit = label.clone();
                                tokio::task::spawn_blocking(move || {
                                    crate::security_autopilot::audit_and_emit(
                                        &home,
                                        &duduclaw_security::audit::AuditEvent::new(
                                            "discord_invalid_session_storm",
                                            label_for_audit,
                                            duduclaw_security::audit::Severity::Warning,
                                            serde_json::json!({
                                                "count_24h": count_24h,
                                                "threshold": INVALID_SESSION_ALERT_THRESHOLD,
                                                "window_hours": INVALID_SESSION_WINDOW_HOURS,
                                                "guidance": "Repeated op-9 within 24h usually means a non-transient Discord-side or token-side problem. Check `gh status discord` and re-validate the bot token in the dashboard."
                                            }),
                                        ),
                                    );
                                });
                                // Reset so we don't re-fire on every subsequent
                                // event. New storms must accumulate THRESHOLD
                                // events again before alerting.
                                invalid_session_history.clear();
                            }

                            // Discord requires a 1-5s random delay before reconnecting.
                            let jitter_ms = invalid_session_jitter_ms(
                                std::time::Instant::now().elapsed().subsec_nanos(),
                            );
                            tokio::time::sleep(std::time::Duration::from_millis(jitter_ms)).await;
                            if resumable {
                                break BreakReason::Recoverable;
                            } else {
                                break BreakReason::SessionInvalid;
                            }
                        }

                        _ => {}
                    }
                }

                Some(()) = heartbeat_rx.recv() => {
                    // Check for zombied connection: if we sent a heartbeat
                    // but never got an ACK before the next heartbeat fires,
                    // the connection is dead.
                    if awaiting_heartbeat_ack {
                        let elapsed = last_heartbeat_ack.elapsed();
                        warn!(
                            "Discord [{label}] no heartbeat ACK received in {:.1}s — zombied connection, reconnecting",
                            elapsed.as_secs_f64()
                        );
                        break BreakReason::Recoverable;
                    }

                    let seq_val = session_seq.load(Ordering::Relaxed);
                    let seq_json: Value = if seq_val == u64::MAX {
                        Value::Null
                    } else {
                        Value::Number(seq_val.into())
                    };
                    let hb = json!({ "op": 1, "d": seq_json });
                    if write.send(Message::Text(hb.to_string().into())).await.is_err() {
                        break BreakReason::Recoverable;
                    }
                    awaiting_heartbeat_ack = true;
                }

                // Stall watchdog: if neither read nor heartbeat fires for
                // 2× heartbeat_interval, the select! is stalled. Without this,
                // a half-closed TCP (FIN never seen) + a frozen heartbeat task
                // would hang forever silently — the exact symptom seen in
                // production at 11:17Z 2026-04-28 where 18 minutes passed
                // with no log output.
                _ = tokio::time::sleep(std::time::Duration::from_secs(
                    (heartbeat_interval_ms / 1000).saturating_mul(2).max(60)
                )) => {
                    let idle = last_message_at.elapsed();
                    warn!(
                        "Discord [{label}] gateway stall watchdog fired (no traffic for {:.0}s), reconnecting",
                        idle.as_secs_f64()
                    );
                    break BreakReason::Recoverable;
                }
            }
        };

        // Cleanup heartbeat
        let mut guard = heartbeat_handle.lock().await;
        if let Some(h) = guard.take() {
            h.abort();
        }
        drop(guard);

        match break_reason {
            BreakReason::Fatal => return,
            BreakReason::SessionInvalid => {
                session_id = None;
                resume_gateway_url = None;
                session_seq.store(u64::MAX, Ordering::Relaxed);
            }
            BreakReason::Recoverable => {}
        }

        // Only escalate failure count if the session never went live this round.
        // A session that worked for hours and then closed cleanly should reconnect
        // at backoff=0, not get penalised.
        if session_live {
            consecutive_failures = 0;
        } else {
            consecutive_failures += 1;
        }
        set_channel_connected(
            &channel_status,
            &label,
            false,
            Some("reconnecting".to_string()),
            Some(&event_tx),
        )
        .await;
    }
}

// ── Message handling ────────────────────────────────────────

/// Quoted-reply context from a MESSAGE_CREATE payload. Discord embeds the
/// full `referenced_message` object (including content) when the message is
/// a reply — no extra API call needed. `None` when the message is not a
/// reply, or the referenced message was deleted (Discord sends `null`).
fn discord_reply_context(data: &Value, bot_id: &str) -> Option<String> {
    let referenced = data.get("referenced_message")?;
    if referenced.is_null() {
        return None;
    }
    let ref_author = referenced.get("author");
    let who = if ref_author.and_then(|a| a["id"].as_str()) == Some(bot_id) {
        channel_format::QUOTED_SELF_LABEL.to_string()
    } else {
        ref_author
            .and_then(|a| a["username"].as_str())
            .unwrap_or("對方")
            .to_string()
    };
    let ref_content = referenced["content"].as_str().unwrap_or("").trim();
    let excerpt = if !ref_content.is_empty() {
        ref_content.to_string()
    } else if referenced["attachments"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        "（附件訊息，無文字）".to_string()
    } else if referenced["embeds"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        "（嵌入內容訊息，無文字）".to_string()
    } else {
        return None;
    };
    Some(channel_format::format_quoted_context(&who, &excerpt))
}

/// Media admission uses the final reply session, including a newly created
/// thread. The caller has already passed the incoming guild/channel policy.
#[allow(clippy::too_many_arguments)]
async fn prepare_discord_attachments(
    data: &Value, token: &str, ctx: &Arc<ReplyContext>, _storage_agent: Option<&str>,
    selected: Option<&str>, session: &str, sender: &str, text: &str,
    combined: &str, policy: &crate::channel_reply::UserAccessPolicy,
    admission: Option<&crate::channel_routes::InboundRoute>,
) -> Result<String, String> {
    match crate::channel_reply::attachment_gate::check_with_route(
        ctx, session, session, sender, text, selected, Some(policy), admission,
    ).await {
        crate::channel_reply::attachment_gate::AttachmentEntry::Proceed => {
            let Some(route) = admission else { return Ok(combined.to_string()); };
            if !route.prepare_session(ctx, session).await {
                return Err(crate::channel_reply::SELECTED_AGENT_UNAVAILABLE.into());
            }
        }
        crate::channel_reply::attachment_gate::AttachmentEntry::SkipFiles => return Ok(combined.to_string()),
        crate::channel_reply::attachment_gate::AttachmentEntry::DropFilesAndContinue(command) => return Ok(command),
        crate::channel_reply::attachment_gate::AttachmentEntry::Refuse(reply) => return Err(reply),
    }
    // WP1.3: download attachments to disk (agent-Readable absolute paths) so
    // office documents can be parsed by skills, not just linked. Files land in
    // the shared `{home}/attachments/` (the DELIVER validator trusts this root
    // too); download failures degrade to a plain URL reference.
    let mut attachment_lines: Vec<String> = Vec::new();
    if let Some(arr) = data["attachments"].as_array() {
        for att in arr {
            let Some(url) = att["url"].as_str() else {
                continue;
            };
            let content_type = att["content_type"]
                .as_str()
                .unwrap_or("application/octet-stream");
            let filename = att["filename"].as_str().unwrap_or("file");
            let mt = crate::media::media_type_from_mime(content_type);
            #[cfg(test)]
            attachment_download_probe::record(token);
            // F5-C (review F4-M1): bounded, so one slow attachment cannot
            // hold an ordinary permit indefinitely.
            if !crate::channel_routes::current(ctx, admission).await { return Err(String::new()); }
            let download = tokio::time::timeout(
                DISCORD_ATTACHMENT_TIMEOUT,
                crate::media::download_url(
                    url,
                    None,
                    crate::media::MAX_FILE_SIZE as usize,
                ),
            )
            .await
            .unwrap_or_else(|_| Err("attachment download timed out".into()));
            match download
            {
                Ok(bytes) => {

                    match crate::media::save_routed_attachment(ctx, admission, &bytes, filename)
                        .await
                    {
                        Ok(path) => {
                            attachment_lines
                                .push(crate::media::format_attachment_ref(&mt, filename, &path));
                        }
                        Err(e) => {
                            warn!("Discord: failed to save attachment {filename}: {e}");
                            attachment_lines.push(format!("[Attached file: {filename}]({url})"));
                        }
                    }
                }
                Err(e) => {
                    warn!("Discord: failed to download attachment {filename}: {e}");
                    attachment_lines.push(crate::media::attachment_download_failed(filename));
                }
            }
        }
    }

    Ok(if attachment_lines.is_empty() {
        combined.to_string()
    } else if combined.is_empty() {
        attachment_lines.join("\n")
    } else {
        format!("{combined}\n\n{}", attachment_lines.join("\n"))
    })
}

async fn handle_message_create(
    data: &Value,
    bot_id: &str,
    http: &reqwest::Client,
    token: &str,
    ctx: &Arc<ReplyContext>,
    agent_name: Option<&str>,
    app_id: &str,
) {
    // Ignore messages from the bot itself or other bots
    let author = data.get("author");
    let author_id = author.and_then(|a| a["id"].as_str()).unwrap_or("");
    let is_bot = author.and_then(|a| a["bot"].as_bool()).unwrap_or(false);

    if author_id == bot_id || is_bot {
        return;
    }

    // F5-C (review F4-M1): a decision-shaped message (verb + full request id
    // after removing this bot's mention) takes no permit until its sender has
    // passed the channel lookup and access check below, then takes one from
    // the decision pool and is answered before any attachment is touched.
    // Ordinary turns take a general permit after checking their route.
    let content = data["content"].as_str().unwrap_or("");
    let decision_text = strip_bot_mention(content, bot_id);
    let decision_shaped = crate::channel_decision_route::DiscordLane::for_message(&decision_text)
        == crate::channel_decision_route::DiscordLane::Decision;
    let permits = crate::channel_decision_route::current_discord_permits();
    let mut _permit = None;

    let channel_id = data["channel_id"].as_str().unwrap_or("");
    let guild_id = match data.get("guild_id") {
        None | Some(Value::Null) => "",
        Some(Value::String(guild)) if !guild.is_empty() => guild.as_str(),
        _ => return,
    };
    let Some(current_channel) =
        discord_verified_message_identity(http, token, channel_id, guild_id).await
    else {
        return;
    };
    let current_session_id = &current_channel.session_id;
    let is_thread = current_channel.is_thread;
    let decision_context = crate::approval::DecisionContext {
        channel: "discord".into(),
        account_id: app_id.into(),
        conversation_id: channel_id.into(),
        principal_id: author_id.into(),
    };
    // The authoritative lookup precedes the fresh SQL read and all session,
    // command, attachment and auto-thread mutations for this inbound turn.
    let access_scope = crate::decision_notify::DecisionAccessScope {
        channel_id: (!guild_id.is_empty()).then_some(channel_id),
        guild_id: (!guild_id.is_empty()).then_some(guild_id),
        session_id: Some(current_session_id),
    };
    let mut status_parent = None;
    let user_access_policy = match crate::decision_notify::read_trusted_channel_access(
        ctx,
        &decision_context,
        access_scope,
    )
    .await
    {
        Ok(policy) => policy,
        Err(_) if !decision_shaped && current_channel.is_thread => {
            let Some(parent) = current_channel.context_group.as_deref() else {
                return;
            };
            let Some(route) =
                crate::channel_routes::admit(ctx, "discord", app_id, current_session_id, author_id)
                    .await
            else {
                return;
            };
            if !crate::channel_routes::discord_threads::verified_source(
                &ctx.home_dir,
                &route,
                parent,
                guild_id,
            ) {
                return;
            }
            let Ok(mut policy) = crate::decision_notify::read_trusted_channel_access(
                ctx,
                &decision_context,
                crate::decision_notify::DecisionAccessScope {
                    channel_id: Some(parent),
                    ..access_scope
                },
            )
            .await
            else {
                return;
            };
            inherit_discord_parent_access(
                &mut policy,
                &format!("discord:{parent}"),
                current_session_id,
            );
            status_parent = Some(parent.to_owned());
            policy
        }
        Err(_) => return,
    };
    if user_access_policy
        .blocked
        .iter()
        .any(|id| id == author_id || id == current_session_id)
    {
        return;
    }

    let message_id = data["id"].as_str().unwrap_or("");
    let user_id = author_id;
    let scope_id = if guild_id.is_empty() { "dm" } else { guild_id };
    let author_name = author
        .and_then(|a| a["username"].as_str())
        .unwrap_or("someone");


    if decision_shaped {
        let scope = crate::decision_notify::DecisionAccessScope {
            channel_id: (!guild_id.is_empty()).then_some(channel_id),
            guild_id: (!guild_id.is_empty()).then_some(guild_id),
            session_id: Some(current_session_id),
        };
        // Full access check (allowlist, pairing, …) before a decision permit:
        // a refused sender gets the uniform refusal without ever holding one.
        let outcome = if crate::decision_notify::check_trusted_decision_access(
            ctx,
            &decision_context,
            scope,
            &decision_text,
        )
        .await
        .is_err()
        {
            Err(crate::channel_decision_route::DECISION_REFUSED.to_string())
        } else {
            _permit = permits
                .acquire(crate::channel_decision_route::DiscordLane::Decision)
                .await;
            crate::decision_notify::route_trusted_decision_fastlane_with_scope(
                ctx,
                &decision_context,
                &decision_text,
                scope,
            )
            .await
            .unwrap_or_else(|| Err(crate::channel_decision_route::DECISION_REFUSED.into()))
        };
        if let Ok(target) = crate::approval::TrustedReplyTarget::new(
            decision_context,
            token.into(),
            channel_id.into(),
            None,
        ) {
            let ack = outcome.unwrap_or_else(|error| format!("⚠️ {error}"));
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                target.sender(http.clone()).send_text(&ack),
            )
            .await;
        }
        return;
    }

    let has_attachments = data["attachments"].as_array().is_some_and(|a| !a.is_empty());
    if content.is_empty() && !has_attachments {
        return;
    }

    // Check if bot is mentioned
    let mentions = data["mentions"].as_array();
    let bot_mentioned = mentions
        .map(|arr| arr.iter().any(|m| m["id"].as_str() == Some(bot_id)))
        .unwrap_or(false);

    // Replying to the bot's own message addresses the bot like an @mention —
    // Discord omits the author from `mentions` when the replier turns the
    // ping off, so the reference itself is the reliable signal.
    let replied_to_bot = data
        .get("referenced_message")
        .and_then(|m| m.get("author"))
        .and_then(|a| a["id"].as_str())
        == Some(bot_id);

    let settings = &ctx.channel_settings;
    if settings
        .refresh_channel_snapshot("discord", scope_id)
        .await
        .is_err()
    {
        return;
    }


    // ── Mention-only filter ──
    // Per-agent bots default to mention-only in guilds to prevent all bots
    // in the same server from responding to every message.
    let default_mention_only = agent_name.is_some();
    let mention_only = settings
        .get_bool(
            "discord",
            scope_id,
            keys::MENTION_ONLY,
            default_mention_only,
        )
        .await;
    if mention_only && !guild_id.is_empty() && !bot_mentioned && !replied_to_bot {
        return; // In guild, mention_only enabled, but bot not mentioned → skip
    }

    // Normal interaction keeps `/pair` verification and hints. The strict
    // bound routers above/below remain must-authorized and reread SQL policy.
    let gate_text = strip_bot_mention(content, bot_id);
    if let Some(reply) = crate::channel_reply::check_user_access_gate_with_policy(
        ctx,
        current_session_id,
        user_id,
        &gate_text,
        &user_access_policy,
    )
    .await
    {
        if !reply.is_empty() {
            let _ =
                send_discord_message(http, token, channel_id, json!({ "content": reply })).await;
        }
        return;
    }

    // WP1.6 (ecosystem): replying to a decision card with a bare verb
    // (「同意」/「拒絕」…) counts as pressing its button — clients without
    // component rendering (watch/embeds-off) still get to decide. Same
    // dispatch (auth + accounting) as a physical press; anything that isn't
    // a whole-message verb on a live card falls through to normal chat.
    if replied_to_bot && !content.is_empty() {
        if let Some(ref_mid) = data
            .get("referenced_message")
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
        {
            if let Some(outcome) = crate::decision_text::route_verified_text_reply(
                ctx, &decision_context,
                &crate::approval::chat_admin::press::PressOrigin {
                    message_id: Some(ref_mid.into()), private: guild_id.is_empty() && discord_private_mail_chat(http, token, channel_id).await,
                    account: crate::chat_link_intercept::account_label("discord", agent_name), dm: channel_id.into(),
                },
                crate::decision_notify::DecisionAccessScope {
                    channel_id: (!guild_id.is_empty()).then_some(channel_id),
                    guild_id: (!guild_id.is_empty()).then_some(guild_id), session_id: Some(current_session_id),
                },
                content,
            )
            .await
            {
                let ack = match outcome {
                    Ok(m) => m,
                    Err(e) => format!("⚠ {e}"),
                };
                let _ =
                    send_discord_message(http, token, channel_id, json!({ "content": ack })).await;
                return;
            }
        }
    }

    let admission = crate::channel_routes::admit(ctx, "discord", app_id, current_session_id, user_id).await
        .map(|route| route.with_provider_event(data["id"].as_str().map(str::to_owned)));
    let mut reserved_owner_text = false;
    if let Some(route) = &admission
        && let Some(direct) = crate::channel_reply::route_request::decide(
            ctx, route, current_session_id, &gate_text, agent_name,
        ).await
    {
        // Owner answers are data. Defer only a pending answer on a provider-
        // verified private surface, without accepting media or quoted history.
        reserved_owner_text = guild_id.is_empty()
            && matches!(crate::owner_ask::chat::reserves_decision_text(&ctx.home_dir, &decision_context), Ok(true))
            && discord_private_mail_chat(http, token, channel_id).await;
        if !reserved_owner_text {
            let reply = crate::channel_reply::route_request::reply(
                ctx, route, current_session_id, user_id, direct,
            ).await;
            if !reply.text.is_empty() {
                let _ = crate::channel_routes::transport(Some(&reply), send_discord_message(
                    http, token, channel_id, json!({"content": reply.text, "allowed_mentions": {"parse": []}}),
                )).await;
            }
            return;
        }
    }
    let has_attachments = has_attachments && !reserved_owner_text;
    let admission = admission.filter(|route| agent_name.is_none_or(|selected| selected == route.agent()));
    if admission.is_none() && !crate::channel_routes::control(&gate_text) {
        if !app_id.is_empty() && (guild_id.is_empty() || bot_mentioned || replied_to_bot)
            && crate::trigger_route::allow_direct_reply("discord", current_session_id, user_id, crate::trigger_route::turn::ReplyKind::Refusal)
        {
            let _ = send_discord_message(http, token, channel_id, json!({"content": crate::channel_routes::SETUP_NOTICE})).await;
        }
        return;
    }
    if let Some(route) = &admission {
        _permit = permits.acquire(crate::channel_decision_route::DiscordLane::General).await;
        if !route.current(ctx).await { return; }
        record_channel_guild(&ctx.home_dir, channel_id, guild_id);
    }
    let auto_thread = current_channel.can_start_thread
        && settings.get_bool("discord", scope_id, keys::AUTO_THREAD, false).await;


    // Strip bot mention from content and append attachment info
    let stripped = strip_bot_mention(content, bot_id);
    let stripped = stripped.trim();

    // ── Quoted-reply context ──
    let combined = if reserved_owner_text {
        stripped.to_string()
    } else {
        match discord_reply_context(data, bot_id) {
            Some(quote_block) if stripped.is_empty() => quote_block,
            Some(quote_block) => format!("{quote_block}\n{stripped}"),
            None => stripped.to_string(),
        }
    };

    // Commands act on the incoming conversation and never create a thread.
    // Ordinary media waits until Discord has returned the actual thread id:
    // channel and thread bindings can select different employees.
    let command_with_files = has_attachments
        && crate::chat_commands::parse_command(combined.trim(), None).is_some();
    // Control commands consume their original text without downloading files.
    let combined = if command_with_files { stripped.to_string() } else { combined };
    let clean_content = combined.trim();
    if clean_content.is_empty() && !has_attachments {
        return;
    }

    info!(
        "📩 Discord [{author_name}] (guild:{guild_id}): {}",
        truncate_bytes(&duduclaw_security::credential_detect::mask(&clean_content), 80)
    );

    if discord_bound_text(clean_content) {
        if let Some(outcome) = crate::decision_notify::route_trusted_decision_fastlane_with_scope(
            ctx,
            &decision_context,
            clean_content,
            crate::decision_notify::DecisionAccessScope {
                channel_id: (!guild_id.is_empty()).then_some(channel_id),
                guild_id: (!guild_id.is_empty()).then_some(guild_id),
                session_id: Some(current_session_id),
            },
        )
        .await
        {
            if let Ok(target) = crate::approval::TrustedReplyTarget::new(
                decision_context,
                token.into(),
                channel_id.into(),
                None,
            ) {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    target
                        .sender(http.clone())
                        .send_text(&outcome.unwrap_or_else(|e| format!("⚠️ {e}"))),
                )
                .await;
            }
            return;
        }
    }

    // ── Chat commands (/status, /new, /handoff, /undo, /rollback, …) ──
    // Intercepted before the AI pipeline and before auto-thread creation
    // (a command should never spawn a new thread). Mirrors slack.rs.
    if crate::chat_commands::is_command(clean_content) {
        if let Some(cmd) = crate::chat_commands::parse_command(clean_content, None) {
            let session_id = current_session_id;
            if auto_thread && admission.is_some() && discord_thread_command(&cmd) {
                let _ = send_discord_message(http, token, channel_id,
                    json!({"content":"請在已開通的對話串內執行這個指令。"})).await;
                return;
            }

            let agent_id = admission.as_ref().map(|route| route.agent()).unwrap_or_default();
            if let Some(route) = &admission && !route.allows_session(ctx, session_id).await { return; }
            // A guild channel/thread is shared by its members: only a
            // verified Admin/Manager may clear it (DMs reset as before).
            if let Some(refusal) = crate::chat_commands::shared_reset_refusal(
                &ctx.home_dir,
                "discord",
                user_id,
                !guild_id.is_empty(),
                &cmd,
            ) {
                let _ = send_discord_message(http, token, channel_id, json!({ "content": refusal })).await;
                return;
            }
            if matches!(cmd, crate::chat_commands::ChatCommand::New) {
                let Some(admission) = admission else { return; };
                let reset = Arc::new(RoutedInteraction {
                    ctx: ctx.clone(),
                    admission,
                    access: StatusAccess::new(app_id, channel_id, user_id, guild_id, status_parent),
                    session: session_id.to_owned(),
                    shared: !guild_id.is_empty(),
                });
                Box::pin(reset.reset_message(http, token)).await;
                return;
            }
            // Real per-channel admin status (fail-closed) — never hardcoded.
            let is_admin =
                crate::channel_reply::is_channel_admin(ctx, "discord", &[user_id, &session_id])
                    .await;
            let caller = crate::chat_commands::CommandCaller::for_channel(&ctx.home_dir, "discord", user_id);
            let origin = crate::chat_commands::CommandOrigin {
                channel: "discord", gate_session: session_id, command_session: session_id,
                sender: user_id, text: clean_content, shared: !guild_id.is_empty(),
            };
            if let Some(refusal) = crate::chat_commands::command_entry_refusal(
                &cmd, ctx, &origin, agent_id,
            ).await {
                if !refusal.is_empty() {
                    let _ = send_discord_message(http, token, channel_id, json!({ "content": refusal })).await;
                }
                return;
            }
            let reply = crate::chat_commands::handle_command_with_caller(
                &cmd,
                ctx,
                &session_id,
                agent_id,
                is_admin,
                &caller,
            )
            .await;
            let _ =
                send_discord_message(http, token, channel_id, json!({ "content": reply })).await;
            return;
        }
    }

    let parent_admission = admission.clone();
    let mut admission = admission;
    let mut user_access_policy = user_access_policy;
    let mut session_id = current_session_id.clone();
    let mut reply_channel_id = channel_id.to_string();
    let mut created_thread = false;
    if auto_thread {
        let Some(parent) = parent_admission.as_ref() else { return; };
        {
            let registry = ctx.registry.read().await;
            if crate::entry_gate::resolve_and_check(&ctx.home_dir, &registry, parent.agent()).is_err() { return; }
        }
        if has_attachments && !command_with_files
            && !matches!(crate::channel_reply::attachment_gate::check_with_route(
                ctx, current_session_id, current_session_id, user_id, clean_content,
                Some(parent.agent()), Some(&user_access_policy), Some(parent),
            ).await, crate::channel_reply::attachment_gate::AttachmentEntry::Proceed)
        { return; }
        let Some((child_id, child_session, child, policy)) = open_authorized_message_thread(
            ctx, http, token, app_id, bot_id, guild_id, channel_id, message_id, user_id,
            agent_name, parent,
        ).await else {
            if parent.current(ctx).await && bot_mentioned
                && crate::trigger_route::allow_direct_reply("discord", current_session_id, user_id, crate::trigger_route::turn::ReplyKind::Refusal)
            {
                let _ = send_discord_message(http, token, channel_id,
                    json!({"content":"這則訊息的對話串尚未開通。請在已綁定的對話串內傳訊，或請管理員調整自動建串設定。"})).await;
            }
            return;
        };
        reply_channel_id = child_id;
        session_id = child_session;
        admission = Some(child);
        user_access_policy = policy;
        status_parent = Some(channel_id.to_owned());
        created_thread = true;
    }
    let is_thread = is_thread || created_thread;
    let effective_agent = admission.as_ref().map(|route| route.agent().to_owned());
    let combined = if has_attachments && !command_with_files && admission.is_some() {
        match prepare_discord_attachments(data, token, ctx, effective_agent.as_deref(),
            effective_agent.as_deref(), &session_id, user_id, stripped, clean_content,
            &user_access_policy, admission.as_ref()).await {
            Ok(text) => text,
            Err(reply) => {
                if !reply.is_empty() {
                    let _ = send_discord_message(http, token, &reply_channel_id, json!({ "content": reply })).await;
                }
                return;
            }
        }
    } else { combined };
    let clean_content = combined.trim();
    if clean_content.is_empty() { return; }
    // Dropping files also removes quoted context. An exempt command that
    // was hidden by that context now needs its command handler, rather than
    // entering the ordinary model pipeline after the earlier intercept.
    let group_turn = crate::channel_reply::group_buffer::GroupTurn::capture(
        ctx, current_channel.context_group.is_some() && crate::channel_routes::allows_adapter_effect(ctx, admission.as_ref(), &session_id, user_id, Some(&user_access_policy)).await, "discord", scope_id,
        current_channel.context_group.as_deref().unwrap_or(""), is_thread.then_some(reply_channel_id.as_str()),
        message_id, user_id, author_name, if content.is_empty() { "[附件]" } else { content },
    ).await;
    if has_attachments && !command_with_files
        && let Some(cmd) = crate::chat_commands::parse_command(clean_content, None)
        && crate::entry_gate::command_is_exempt(&cmd)
    {
        let agent = match agent_selection::command_agent(ctx, effective_agent.as_deref(), &session_id, user_id).await {
            Ok(agent) => agent,
            Err(()) => {
                let _ = send_discord_message(http, token, &reply_channel_id,
                    json!({ "content": crate::channel_reply::SELECTED_AGENT_UNAVAILABLE })).await;
                return;
            }
        };
        let origin = crate::chat_commands::CommandOrigin {
            channel: "discord", gate_session: &session_id, command_session: &session_id,
            sender: user_id, text: clean_content, shared: !guild_id.is_empty(),
        };
        let reply = crate::chat_commands::handle_gated_command(&cmd, ctx, &origin, &agent).await;
        if !reply.is_empty() {
            let _ = send_discord_message(http, token, &reply_channel_id, json!({ "content": reply })).await;
        }
        return;
    }
    #[cfg(test)]
    if ordinary_dispatch_probe::record_if_installed(token, &session_id) {
        return;
    }

    let status_context = crate::approval::DecisionContext {
        channel: "discord".into(),
        account_id: app_id.into(),
        conversation_id: reply_channel_id.clone(),
        principal_id: user_id.into(),
    };
    let turn_status = crate::channel_routes::TurnStatus::new(
        ctx.clone(), admission.clone(), &session_id, user_id,
        Some(StatusAccess { context: status_context, guild: guild_id.to_owned(), parent: status_parent }),
    ).await;

    // ── Typing indicator (RAII guard ensures cleanup on panic/early return) ──
    let typing_guard = {
        let typing_http = http.clone();
        let typing_token = token.to_string();
        let typing_channel = reply_channel_id.clone();
        let typing_status = turn_status.clone();
        #[cfg(test)]
        let typing_home = ctx.home_dir.clone();
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag_clone = flag.clone();
        // F6fb item 9: helper tasks of a handler stop with the bot.
        let handle = crate::isolation_label_bots::spawn_scoped(async move {
            if !typing_status.wait_until_bound().await {
                return;
            }
            let mut consecutive_failures = 0u32;
            while flag_clone.load(Ordering::Relaxed) {
                let url = format!("{DISCORD_API}/channels/{typing_channel}/typing");
                #[cfg(test)]
                let url = routing_test_transport::url(&typing_home, &typing_token, &url);
                let request = typing_http.post(&url)
                    .header("Authorization", format!("Bot {typing_token}"));
                match typing_status.transport(async { request.send_authorized().await }).await {
                    Ok(resp) if resp.status().as_u16() == 429 => {
                        // Rate limited — back off and stop
                        warn!("Discord typing rate limited, stopping indicator");
                        break;
                    }
                    Err(_) => {
                        consecutive_failures += 1;
                        if consecutive_failures >= 3 {
                            break; // Stop after 3 consecutive failures
                        }
                    }
                    _ => {
                        consecutive_failures = 0;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            }
        });
        TypingGuard { flag, handle }
    };

    // ── Progress callback (edit-in-place to avoid flooding) ──
    let last_progress = Arc::new(std::sync::Mutex::new(
        std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(60))
            .unwrap_or_else(std::time::Instant::now),
    ));
    let progress_tracker = Arc::new(DiscordProgressTracker::new(
        http.clone(),
        token.to_string(),
        reply_channel_id.clone(),
        #[cfg(test)]
        ctx.home_dir.clone(),
        turn_status.clone(),
    ));
    let progress_tracker_cb = progress_tracker.clone();
    let on_progress: crate::channel_reply::ProgressCallback = Box::new(move |event| {
        // Allowlist (thinking display, 2026-10): Discord had no event filter
        // at all, so dashboard-only events (Step / ModelInfo) were posted as
        // EMPTY messages and used up the 30 s progress throttle. Filter
        // before the throttle so they cannot delay a real progress line.
        if !forwards_progress(&event) {
            return;
        }
        let mut last = match last_progress.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let throttle = crate::channel_capabilities::progress_throttle_secs("discord").unwrap_or(30);
        if last.elapsed().as_secs() < throttle {
            return;
        }
        *last = std::time::Instant::now();
        drop(last);

        let msg_text = event.to_display();
        let tracker = progress_tracker_cb.clone();
        crate::isolation_label_bots::spawn_scoped(async move {
            tracker.update(msg_text).await;
        });
    });
    // Thinking display: one editable status message (spoiler summary for
    // senders allowed to see it; mentions disabled).
    let thinking = crate::thinking::channel_presenter::ChannelThinking::new(
        "discord",
        !guild_id.is_empty(),
        crate::trigger_route::texts::lang_for(&ctx.home_dir),
        Some(Arc::new(crate::thinking::channel_status::RoutedStatusSurface {
            inner: crate::thinking::channel_surfaces::DiscordStatus {
                http: http.clone(),
                token: token.to_string(),
                channel_id: reply_channel_id.clone(),
            },
            turn: turn_status.clone(),
        })),
    );
    let on_progress = thinking.wrap(on_progress);

    // No guild ID also describes group DMs. Only a fresh authenticated
    // channel lookup can attest a one-to-one audience for mail confirmation.
    let private_mail_chat = guild_id.is_empty() && reply_channel_id == channel_id
        && discord_private_mail_chat(http, token, channel_id).await;
    let context = crate::approval::DecisionContext {
        channel: "discord".into(),
        account_id: app_id.into(),
        conversation_id: reply_channel_id.clone(),
        principal_id: user_id.into(),
    };
    let target = crate::approval::TrustedReplyTarget::new(
        context,
        token.to_string(),
        reply_channel_id.clone(),
        None,
    )
    .map(|target| {
        target
            .with_chat_type(private_mail_chat.then_some("1"))
            .with_user_access_policy(user_access_policy)
            .with_decision_access_scope(crate::decision_notify::DecisionAccessScope {
                channel_id: (!guild_id.is_empty()).then_some(reply_channel_id.as_str()),
                guild_id: (!guild_id.is_empty()).then_some(guild_id),
                session_id: Some(&session_id),
            })
    });
    let guarded = turn_status.scope(crate::ccr_runtime::ATTESTED_ONE_TO_ONE.scope(
        private_mail_chat.then(|| crate::ccr_runtime::OneToOneAttestation::discord_dm(channel_id, user_id)).flatten(),
        group_turn.scope(crate::computer_use_sessions::attended::verified_channel_message(&session_id, user_id, false, thinking.scope(crate::channel_routes::guarded(ctx, admission.as_ref(), app_id, crate::approval::scope_trusted_reply(target, crate::interactive_activity::human_turn_scope(&ctx.home_dir, async {
        if let Some(agent) = &effective_agent {
            build_guarded_reply_for_agent(
                clean_content,
                ctx,
                agent,
                &session_id,
                user_id,
                Some(on_progress),
            )
            .await
        } else {
            build_guarded_reply_with_session(
                clean_content,
                ctx,
                &session_id,
                user_id,
                Some(on_progress),
            )
            .await
        }
    }))))))))
    .await;
    // Default routing may have selected a bound or explicitly called employee.
    // Attribute the reply to that actual selection instead of guessing main.
    let display_name = guarded.answered_by.as_ref().map(|who| who.display_name.clone());

    // Stop typing (explicit drop; also runs automatically on panic via Drop)
    drop(typing_guard);

    // The interim message belongs to this completed turn.
    progress_tracker.finish().await;

    // WP1.3: 📎DELIVER: outbound — upload any generated files to Discord and
    // strip the marker. Byte-identical no-op when no marker is present.
    let reply = {
        let sender = crate::channel_sender::DiscordSender {
            bot_token: token.to_string(),
            channel_id: reply_channel_id.clone(),
            user_id: user_id.to_string(),
            http: http.clone(),
        };
        if !guarded.still_valid().await {
            thinking.abandon().await;
            return;
        }
        if let Some(answered) = &guarded.answered_by {
            let delivery = crate::channel_reply::deliver_documents_for_reply_guarded(
                ctx.as_ref(),
                Some(&answered.id),
                guarded.text.clone(),
                &sender,
                Some(&guarded),
            );
            #[cfg(test)]
            let delivered = routing_test_transport::scope_sender(&ctx.home_dir, delivery).await;
            #[cfg(not(test))]
            let delivered = delivery.await;
            delivered
        } else {
            // A refused/unresolved turn cannot borrow main's document folder.
            crate::office_docs::parse_deliverables(&guarded.text).0
        }
    };

    // ── Guard: don't send empty replies (Discord rejects empty content) ──
    if reply.trim().is_empty() {
        warn!(channel_id, "Discord: reply is empty — skipping send");
        thinking.abandon().await;
        return;
    }
    // The thinking status becomes "思考了 N 秒" (+ spoiler) above the answer.
    let _ = thinking.finish().await;

    // ── Send reply with embed + buttons (respecting per-guild response_mode) ──
    let response_mode = channel_format::ResponseMode::parse(
        &settings
            .get_with_fallback("discord", scope_id, keys::RESPONSE_MODE, "auto")
            .await,
    );
    let mut payloads = channel_format::to_discord_messages_mode(
        &reply,
        display_name.as_deref(),
        false,
        response_mode,
    );

    // Reply to the original message so the sender gets a notification
    // (on the FIRST message only). Skip message_reference when:
    // 1. We just created a new thread (original message is in the parent channel)
    // 2. The reply target channel differs from the original message's channel
    //    (can happen when thread detection missed or gateway state is stale)
    if reply_channel_id == channel_id {
        if let Some(obj) = payloads.first_mut().and_then(|p| p.as_object_mut()) {
            obj.insert(
                "message_reference".to_string(),
                json!({
                    "message_id": message_id,
                    "channel_id": channel_id,
                    "fail_if_not_exists": false,
                }),
            );
        }
    }

    // Add conversation buttons to the LAST message of the reply — the P1
    // goal-intent confirmation buttons when this is the specific reply that
    // just appended the confirmation menu, otherwise the ordinary
    // conversation-control buttons (unchanged from before P1). A raced/
    // consumed nonce degrades to the ordinary buttons; the text menu
    // embedded in `reply` still works fine on its own.
    let buttons = if crate::goal_intent::reply_has_confirmation_menu(&reply) {
        admission.as_ref().and_then(|route| {
            crate::goal_intent::discord_button_nonce(&route.session_id(), &turn_status)
        }).map(|nonce| channel_format::discord_gintent_buttons(nonce, crate::trigger_route::texts::lang_for(&ctx.home_dir)))
            .unwrap_or_else(|| channel_format::discord_conversation_buttons(&session_id))
    } else {
        channel_format::discord_conversation_buttons(&session_id)
    };
    if let Some(obj) = payloads.last_mut().and_then(|p| p.as_object_mut()) {
        obj.insert("components".to_string(), json!([buttons]));
    }

    // ── Send every message (long replies span several; nothing is dropped) ──
    let delivery = group_turn.delivery(ctx, guarded.answered_by.as_ref(), is_thread.then_some(reply_channel_id.as_str()));
    let mut sent = false;
    for payload in payloads {
        if !guarded.still_valid().await {
            return;
        }
        if let Err(e) = delivery.scope(crate::channel_routes::transport(Some(&guarded), send_discord_message(http, token, &reply_channel_id, payload))).await {
            warn!(
                channel_id = %e.channel_id,
                status = ?e.status,
                "Discord reply delivery failed: {e}"
            );
            let event = crate::protocol::WsFrame::event(
                "channels.send_failed",
                json!({
                    "channel": "discord",
                    "target_channel_id": e.channel_id,
                    "http_status": e.status,
                    "error": e.detail,
                    "timestamp": chrono::Utc::now().to_rfc3339(),
                }),
            );
            if let Ok(json) = serde_json::to_string(&event) {
                let _ = ctx.event_tx.send(json);
            }
            break; // don't spam retries for the remaining chunks of one reply
        }
        sent = true;
    }


    // ── Guide message in original channel when a new thread was created ──
    // Users may not notice the thread indicator on their message, so send a
    // brief pointer in the channel (as a reply) that auto-deletes after 30s.
    if created_thread && sent && guarded.still_valid().await
        && let Some(parent) = parent_admission
    {
        let authority = duduclaw_mcp_boundary::io_authority::capture();
        let access = Arc::new(RoutedInteraction {
            ctx: ctx.clone(),
            admission: parent,
            access: StatusAccess::new(app_id, channel_id, user_id, guild_id, None),
            session: current_session_id.to_owned(),
            shared: true,
        });
        let http = http.clone();
        let token = token.to_owned();
        let message_id = message_id.to_owned();
        crate::isolation_label_bots::spawn_scoped(async move {
            authority
                .scope(send_thread_guide(&http, &token, access, &message_id))
                .await;
        });
    }
}

async fn send_thread_guide(
    http: &reqwest::Client,
    token: &str,
    access: Arc<RoutedInteraction>,
    message_id: &str,
) {
    let channel = &access.access.context.conversation_id;
    let url = format!("{DISCORD_API}/channels/{channel}/messages");
    #[cfg(test)]
    let url = routing_test_transport::url(&access.ctx.home_dir, token, &url);
    let request = http
        .post(&url)
        .header("Authorization", format!("Bot {token}"))
        .json(&json!({
            "content": "💬 已在對話串中回覆 ↓",
            "message_reference": {
                "message_id": message_id,
                "channel_id": channel,
                "fail_if_not_exists": false,
            },
        }));
    let Some(id) =
        crate::channel_routes::check_transport(access.clone(), post_discord_transient(request))
            .await
    else {
        return;
    };

    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    let url = format!("{DISCORD_API}/channels/{channel}/messages/{id}");
    #[cfg(test)]
    let url = routing_test_transport::url(&access.ctx.home_dir, token, &url);
    let request = http
        .delete(&url)
        .header("Authorization", format!("Bot {token}"));
    let _ =
        crate::channel_routes::check_transport(access, async { request.send_authorized().await })
            .await;
}

#[derive(Default)]
struct DiscordProgressState {
    id: Option<String>,
    finished: bool,
}

struct DiscordProgressTracker {
    http: reqwest::Client,
    token: String,
    channel: String,
    #[cfg(test)]
    home: std::path::PathBuf,
    status: Arc<crate::channel_routes::TurnStatus>,
    finished: std::sync::atomic::AtomicBool,
    state: tokio::sync::Mutex<DiscordProgressState>,
}

impl DiscordProgressTracker {
    fn new(
        http: reqwest::Client,
        token: String,
        channel: String,
        #[cfg(test)] home: std::path::PathBuf,
        status: Arc<crate::channel_routes::TurnStatus>,
    ) -> Self {
        Self {
            http,
            token,
            channel,
            #[cfg(test)]
            home,
            status,
            finished: std::sync::atomic::AtomicBool::new(false),
            state: tokio::sync::Mutex::new(DiscordProgressState::default()),
        }
    }

    async fn update(&self, msg_text: String) {
        let mut state = self.state.lock().await;
        if state.finished || self.finished.load(Ordering::Acquire) {
            return;
        }
        match state.id.as_deref() {
            Some(msg_id) => {
                let url = format!("{DISCORD_API}/channels/{}/messages/{msg_id}", self.channel);
                #[cfg(test)]
                let url = routing_test_transport::url(&self.home, &self.token, &url);
                self.status
                    .transport(async {
                        let _ = self
                            .http
                            .patch(&url)
                            .header("Authorization", format!("Bot {}", self.token))
                            .json(&json!({ "content": msg_text }))
                            .send_authorized()
                            .await;
                    })
                    .await;
            }
            None => {
                let url = format!("{DISCORD_API}/channels/{}/messages", self.channel);
                #[cfg(test)]
                let url = routing_test_transport::url(&self.home, &self.token, &url);
                let posted = self
                    .status
                    .transport(async {
                        let request = self
                            .http
                            .post(&url)
                            .header("Authorization", format!("Bot {}", self.token))
                            .json(&json!({ "content": msg_text }));
                        post_discord_transient(request).await
                    })
                    .await;
                if let Some(id) = posted {
                    if self.finished.load(Ordering::Acquire) {
                        self.delete_message(&id).await;
                    } else {
                        state.id = Some(id);
                    }
                }
            }
        }
    }

    async fn finish(&self) {
        self.finished.store(true, Ordering::Release);
        let pmid = {
            let mut state = self.state.lock().await;
            state.finished = true;
            state.id.take()
        };
        if let Some(pmid) = pmid {
            self.delete_message(&pmid).await;
        }
    }

    async fn delete_message(&self, msg_id: &str) {
        let url = format!("{DISCORD_API}/channels/{}/messages/{msg_id}", self.channel);
        #[cfg(test)]
        let url = routing_test_transport::url(&self.home, &self.token, &url);
        let _ = self
            .status
            .cleanup(async {
                self.http
                    .delete(&url)
                    .header("Authorization", format!("Bot {}", self.token))
                    .send_authorized()
                    .await
            })
            .await;
    }
}

async fn post_discord_transient(request: reqwest::RequestBuilder) -> Option<String> {
    let response = request.send_authorized().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    body["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        .map(str::to_owned)
}

/// Strip `<@BOT_ID>` mentions from message content.
fn strip_bot_mention(text: &str, bot_id: &str) -> String {
    text.replace(&format!("<@{bot_id}>"), "")
        .replace(&format!("<@!{bot_id}>"), "") // Nickname mention variant
        .trim()
        .to_string()
}

/// Create a thread from a message. Returns the thread channel_id.
/// Discord's allowed `auto_archive_duration` values (minutes). Anything
/// else (unset, malformed) is the 24 h default.
fn thread_archive_minutes(raw: &str) -> u32 {
    match raw.trim().parse::<u32>() {
        Ok(m @ (60 | 1440 | 4320 | 10080)) => m,
        _ => 1440,
    }
}

fn discord_thread_name(content: &str) -> String {
    // Thread name: first 97 chars, filter control characters (safe for CJK multi-byte)
    let name: String = content
        .chars()
        .filter(|c| !c.is_control())
        .take(97)
        .collect();
    if content.chars().filter(|c| !c.is_control()).count() > 97 {
        format!("{name}...")
    } else {
        name
    }
}

fn discord_thread_command(command: &crate::chat_commands::ChatCommand) -> bool {
    use crate::chat_commands::ChatCommand;
    matches!(command, ChatCommand::Undo(_) | ChatCommand::Rollback | ChatCommand::Handoff(_)
        | ChatCommand::New | ChatCommand::Compact | ChatCommand::Usage)
}

#[cfg(test)]
#[tokio::test]
async fn rm246_discord_child_creation_requires_exact_parent_actor_and_verified_child() {
    let (home, ctx, _runtime, _calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user("discord@example.test", "Synthetic", "Synthetic-234567", duduclaw_auth::UserRole::Employee).unwrap();
    db.bind_agent(&user.id, "worker", duduclaw_auth::AccessLevel::Operator).unwrap();
    db.bind_channel_identity(&user.id, "discord", "42", true).unwrap();
    ctx.channel_settings.set("discord", "500", keys::AUTO_THREAD, "true").await.unwrap();
    let parent = ("discord", "app", "discord:100", "42", user.id.as_str(), "worker");
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), "discord-parent", &[parent]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    let live = crate::channel_routes::admit(&ctx, "discord", "app", "discord:100", "42")
        .await
        .unwrap();
    let api = crate::test_channel_provider::TestChannelProvider::start().await;
    let http = reqwest::Client::new();
    let open = |message| open_authorized_message_thread(&ctx, &http, &api.token, "app", "bot", "500", "100", message, "42", None, &live);
    assert!(crate::channel_routes::admit(&ctx, "discord", "app", "discord:thread:200", "42").await.is_none());
    ctx.channel_settings.set("discord", "500", keys::AUTO_THREAD, "false").await.unwrap();
    assert!(open("200").await.is_none());
    ctx.channel_settings.set("discord", "500", keys::AUTO_THREAD, "true").await.unwrap();
    assert!(api.requests().is_empty());
    api.enqueue_response("/channels/201", json!({"__status":404}));
    api.enqueue_response("/channels/100/messages/201/threads", json!({"id":"201"}));
    api.enqueue_response(
        "/channels/201",
        json!({"id":"201","guild_id":"500","type":11,"parent_id":"999"}),
    );
    assert!(open("201").await.is_none());
    assert!(open("201").await.is_none());
    assert!(
        crate::channel_routes::admit(&ctx, "discord", "app", "discord:thread:201", "42")
            .await
            .is_none()
    );
    api.enqueue_response("/channels/200", json!({"__status":404}));
    api.enqueue_response("/channels/100/messages/200/threads", json!({"id":"200"}));
    api.enqueue_response("/channels/200", json!({"id":"200","guild_id":"500","type":11,"parent_id":"100"}));
    let (id, session, admitted, _) = open("200").await.unwrap();
    assert_eq!((id.as_str(), session.as_str()), ("200", "discord:thread:200"));
    assert!(crate::channel_routes::admit(&ctx, "discord", "app", &session, "43").await.is_none());
    assert!(admitted.matches("discord", "app", &session, "42"));
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), "discord-revoked", &[]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    assert!(!admitted.current(&ctx).await);
    assert!(
        crate::channel_routes::admit(&ctx, "discord", "app", &session, "42")
            .await
            .is_none()
    );
}

#[cfg(test)]
#[tokio::test]
async fn rm246_discord_compensation_archives_only_the_verified_thread() {
    let api = crate::test_channel_provider::TestChannelProvider::start().await;
    let http = reqwest::Client::new();
    api.enqueue_response("/channels/123", json!({"id":"123","guild_id":"456","type":11,"parent_id":"999","owner_id":"bot","name":"synthetic-thread"}));
    assert!(!compensate_discord_thread(&http, &api.token, "123", "456", "789", "bot", "synthetic-thread").await);
    assert_eq!(api.requests().len(), 1);
    api.enqueue_response("/channels/123", json!({"id":"123","guild_id":"456","type":11,"parent_id":"789","owner_id":"bot","name":"synthetic-thread"}));
    api.enqueue_response("/channels/123", json!({"id":"123","thread_metadata":{"archived":true}}));
    assert!(compensate_discord_thread(&http, &api.token, "123", "456", "789", "bot", "synthetic-thread").await);
    let requests = api.requests();
    let archived = requests.iter().filter(|request| request.method == "PATCH").collect::<Vec<_>>();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].body["archived"], true);
}

#[derive(Clone)]
pub(crate) struct StatusAccess {
    context: crate::approval::DecisionContext,
    guild: String,
    parent: Option<String>,
}

impl StatusAccess {
    pub(crate) fn new(app: &str, channel: &str, sender: &str, guild: &str, parent: Option<String>) -> Self {
        Self {
            context: crate::approval::DecisionContext {
                channel: "discord".into(),
                account_id: app.into(),
                conversation_id: channel.into(),
                principal_id: sender.into(),
            },
            guild: guild.into(),
            parent,
        }
    }

    pub(crate) fn goal_source(&self) -> (&str, Option<&str>) {
        (&self.context.conversation_id, (!self.guild.is_empty()).then_some(self.guild.as_str()))
    }

    pub(crate) async fn read(
        &self,
        ctx: &ReplyContext,
        route: &crate::channel_routes::InboundRoute,
        session: &str,
    ) -> Option<crate::channel_reply::UserAccessPolicy> {
        self.read_snapshot(ctx, route, session).await.map(|(policy, _)| policy)
    }

    async fn read_snapshot(
        &self,
        ctx: &ReplyContext,
        route: &crate::channel_routes::InboundRoute,
        session: &str,
    ) -> Option<(
        crate::channel_reply::UserAccessPolicy,
        crate::decision_notify::ChannelAccessSnapshot,
    )> {
        let guild = (!self.guild.is_empty()).then_some(self.guild.as_str());
        let channel = self.parent.as_deref().unwrap_or(self.context.conversation_id.as_str());
        let scope = crate::decision_notify::DecisionAccessScope {
            channel_id: guild.map(|_| channel),
            guild_id: guild,
            session_id: Some(session),
        };
        let (mut policy, rows) = crate::decision_notify::read_trusted_channel_access_snapshot(
            ctx, &self.context, scope,
        ).await.ok()?;
        if let Some(parent) = &self.parent {
            if !crate::channel_routes::discord_threads::verified_source(
                &ctx.home_dir, route, parent, &self.guild,
            ) {
                return None;
            }
            let parent_session = format!("discord:{parent}");
            if crate::channel_reply::check_command_access_with_policy(
                ctx, &parent_session, &self.context.principal_id, "", &policy,
            ).await.is_some() {
                return None;
            }
            inherit_discord_parent_access(&mut policy, &parent_session, session);
        }
        Some((policy, rows))
    }
}

/// Application commands and component presses use the same exact provider
/// subject. These controls do not open a conversation or start a model.
struct RoutedInteraction {
    ctx: Arc<ReplyContext>,
    admission: crate::channel_routes::InboundRoute,
    access: StatusAccess,
    session: String,
    shared: bool,
}

impl RoutedInteraction {
    async fn admit(
        ctx: &Arc<ReplyContext>,
        mut access: StatusAccess,
        session: String,
        dedicated: Option<&str>,
        shared: bool,
    ) -> Option<Arc<Self>> {
        let admission = crate::channel_routes::admit(
            ctx, "discord", &access.context.account_id, &session, &access.context.principal_id,
        ).await?;
        if dedicated.is_some_and(|agent| agent != admission.agent()) {
            return None;
        }
        access.parent = access.parent.filter(|parent| {
            crate::channel_routes::discord_threads::verified_source(
                &ctx.home_dir, &admission, parent, &access.guild,
            )
        });
        // Use the child policy first. A ready, verified thread can also use
        // its parent's authorized access without changing its route target.
        let parent = access.parent.take();
        if access.read(ctx, &admission, &session).await.is_none() {
            access.parent = parent;
        }
        Some(Arc::new(Self { ctx: ctx.clone(), admission, access, session, shared }))
    }

    fn reset_role_refused(&self) -> bool {
        self.shared && crate::decision_notify::bound_shared_reset_refused(
            &self.ctx.home_dir, "discord", &self.access.context.principal_id,
        )
    }

    /// Ordinary /new uses the route already admitted for MESSAGE_CREATE.
    async fn reset_message(self: Arc<Self>, http: &reqwest::Client, token: &str) {
        let home = &self.ctx.home_dir;
        let sender = &self.access.context.principal_id;
        if !self.admission.matches("discord", &self.access.context.account_id, &self.session, sender)
            || self.reset_role_refused()
        {
            return;
        }
        let exact_session = self.admission.session_id();
        let owner = self.admission.owner_digest();
        let generation = {
            let conn = self.ctx.session_manager.acquire().await;
            crate::session_origin::store::inbound_identity(&conn, &exact_session).ok().flatten()
                .filter(|(agent, _, digest)| {
                    agent == self.admission.agent() && digest.as_deref() == Some(owner.as_str())
                })
                .map(|(_, generation, _)| generation)
        };
        let Some(generation) = generation else { return; };
        let Some((policy, rows)) = self.access.read_snapshot(
            &self.ctx, &self.admission, &self.session,
        ).await else { return; };
        if crate::channel_reply::check_command_access_with_policy(
            &self.ctx, &self.session, sender, "", &policy,
        ).await.is_some() {
            return;
        }
        let takeover = crate::session::routed_takeover::ordinary_delivery_lease(
            home, self.admission.clone(),
        ).await;
        if !takeover.still_valid().await {
            return;
        }
        let change = self.ctx.session_manager.clear_routed_history(
            home, &self.admission, &exact_session, false, false,
            || {
                duduclaw_mcp_boundary::io_authority::verify_before_io()
                    .map_err(|error| error.to_string())?;
                // The session transaction reserves the same database that
                // holds the current room ACL and the takeover state.
                let conn = crate::session_origin::store::open_existing_sessions(
                    home, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                let scope = if self.shared { self.access.guild.as_str() } else { "global" };
                let mut statement = conn.prepare(
                    "SELECT scope_id,key,value FROM channel_settings WHERE channel_type='discord'
                     AND scope_id IN ('global',?1) ORDER BY scope_id,key",
                ).map_err(|error| error.to_string())?;
                let live_rows = statement.query_map([scope], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                }).map_err(|error| error.to_string())?
                    .collect::<rusqlite::Result<Vec<_>>>().map_err(|error| error.to_string())?;
                let same_generation = crate::session_origin::store::inbound_identity(&conn, &exact_session)
                    .map_err(|error| error.to_string())?
                    .is_some_and(|(agent, epoch, digest)| {
                        agent == self.admission.agent() && epoch == generation
                            && digest.as_deref() == Some(owner.as_str())
                    });
                if live_rows != rows || !same_generation || self.reset_role_refused()
                    || !crate::session::routed_takeover::ordinary_delivery_allowed(home, &self.admission)
                {
                    return Err("Discord /new authorization changed".into());
                }
                Ok(())
            },
        ).await;
        if !matches!(change, Ok(Ok(crate::session::RoutedHistoryChange::Cleared))) {
            return;
        }
        self.ctx.voice_failure_notices.lock().await.remove(&exact_session);
        let check = Arc::new(MessageResetReply { reset: self.clone(), takeover, exact_session });
        let _ = crate::channel_routes::check_transport(check, send_discord_message(
            http, token, &self.access.context.conversation_id,
            json!({ "content": "✅ Session cleared. Starting fresh!" }),
        )).await;
    }

    async fn reset(&self, payload: &str) -> Option<&'static str> {
        use crate::channel_routes::LiveTransportCheck;

        // Older buttons carry a session hint. It can only narrow the
        // interaction's authenticated room; the writer always uses the route.
        if !payload.is_empty() && !self.admission.covers_session(payload) {
            return None;
        }
        if !self.valid().await {
            return None;
        }
        if self.reset_role_refused() {
            return Some(crate::chat_commands::GROUP_RESET_REFUSED);
        }
        let session = self.admission.session_id();
        let change = self.ctx.session_manager.clear_routed_history(
            &self.ctx.home_dir, &self.admission, &session, false, false,
            || {
                duduclaw_mcp_boundary::io_authority::verify_before_io()
                    .map_err(|error| error.to_string())?;
                if self.reset_role_refused() {
                    return Err(crate::chat_commands::GROUP_RESET_REFUSED.into());
                }
                Ok(())
            },
        ).await;
        if !matches!(change, Ok(Ok(crate::session::RoutedHistoryChange::Cleared))) {
            return None;
        }
        self.ctx.voice_failure_notices.lock().await.remove(&session);
        Some("✅ 已開啟新的對話")
    }
}

#[async_trait::async_trait]
impl crate::channel_routes::LiveTransportCheck for RoutedInteraction {
    async fn valid(&self) -> bool {
        let Some(policy) = self.access.read(&self.ctx, &self.admission, &self.session).await else {
            return false;
        };
        self.admission.current(&self.ctx).await
            && self.admission.matches_reply_session(&self.session, &self.access.context.principal_id)
            && crate::channel_reply::check_command_access_with_policy(
                &self.ctx, &self.session, &self.access.context.principal_id, "", &policy,
            ).await.is_none()
    }
}

struct MessageResetReply {
    reset: Arc<RoutedInteraction>,
    takeover: duduclaw_llm::CcrDeliveryGuards,
    exact_session: String,
}

#[async_trait::async_trait]
impl crate::channel_routes::LiveTransportCheck for MessageResetReply {
    async fn valid(&self) -> bool {
        if !crate::channel_routes::LiveTransportCheck::valid(self.reset.as_ref()).await || self.reset.reset_role_refused() || !self.takeover.still_valid().await {
            return false;
        }
        let conn = self.reset.ctx.session_manager.acquire().await;
        // A reopened generation must not receive the old command's reply.
        conn.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)", [&self.exact_session],
            |row| row.get::<_, bool>(0)).is_ok_and(|exists| !exists)
    }
}

fn inherit_discord_parent_access(
    policy: &mut crate::channel_reply::UserAccessPolicy,
    parent: &str,
    child: &str,
) {
    if let Some(allowed) = &mut policy.allowed
        && allowed.iter().any(|entry| entry == parent)
    {
        allowed.push(child.to_owned());
    }
}

#[allow(clippy::too_many_arguments)]
async fn open_authorized_message_thread(
    ctx: &ReplyContext, http: &reqwest::Client, token: &str, app: &str, bot: &str, guild: &str,
    parent_id: &str, message_id: &str, actor: &str, dedicated: Option<&str>,
    parent: &crate::channel_routes::InboundRoute,
) -> Option<(String, String, crate::channel_routes::InboundRoute, crate::channel_reply::UserAccessPolicy)> {
    // Discord's Start Thread from Message creates a child with the source
    // message ID. Only this message can inherit this actor's parent grant.
    if message_id.is_empty() || !message_id.bytes().all(|byte| byte.is_ascii_digit())
        || guild.is_empty() || bot.is_empty()
        || dedicated.is_some_and(|agent| parent.agent() != agent)
        || !parent.matches("discord", app, &format!("discord:{parent_id}"), actor)
    { return None; }
    let planned = format!("discord:thread:{message_id}");
    if crate::channel_routes::admit(ctx, "discord", app, &planned, actor).await
        .is_some_and(|child| child.agent() != parent.agent()) { return None; }
    let decision = crate::approval::DecisionContext { channel: "discord".into(), account_id: app.into(),
        conversation_id: message_id.into(), principal_id: actor.into() };
    let scope = crate::decision_notify::DecisionAccessScope {
        channel_id: Some(message_id), guild_id: Some(guild), session_id: Some(&planned),
    };
    let parent_session = format!("discord:{parent_id}");
    let parent_context = crate::approval::DecisionContext { conversation_id: parent_id.into(), ..decision.clone() };
    let parent_scope = crate::decision_notify::DecisionAccessScope {
        channel_id: Some(parent_id), guild_id: Some(guild), session_id: Some(&parent_session),
    };
    let allowed = || async {
        let source =
            crate::decision_notify::read_trusted_channel_access(ctx, &parent_context, parent_scope)
                .await
                .ok()?;
        let mut child = crate::decision_notify::read_trusted_channel_access(
            ctx,
            &decision,
            crate::decision_notify::DecisionAccessScope {
                channel_id: Some(parent_id),
                ..scope
            },
        )
        .await
        .ok()?;
        inherit_discord_parent_access(&mut child, &parent_session, &planned);
        if crate::channel_reply::check_user_access_gate_with_policy(
            ctx, &planned, actor, "", &child,
        )
        .await
        .is_some()
            || crate::channel_reply::check_user_access_gate_with_policy(
                ctx,
                &parent_session,
                actor,
                "",
                &source,
            )
            .await
            .is_some()
            || !ctx
                .channel_settings
                .get_bool("discord", guild, keys::AUTO_THREAD, false)
                .await
            || !parent.current(ctx).await
        {
            return None;
        }
        Some(child)
    };
    allowed().await?;
    let minutes = thread_archive_minutes(
        &ctx.channel_settings
            .get_with_fallback("discord", guild, keys::THREAD_ARCHIVE_MINUTES, "1440")
            .await,
    );
    // Provider retries can race old threads. Only an observed 404 before
    // POST permits this operation to compensate the resulting resource.
    if !matches!(discord_thread_probe(http, token, message_id).await, Some(None))
        || allowed().await.is_none()
    { return None; }
    let receipts = &ctx.home_dir;
    let title = format!("AI 對話 · {}", uuid::Uuid::new_v4().simple());
    let operation =
        crate::channel_routes::discord_threads::reserve(receipts, parent, guild, message_id, &title)
            .ok()?;
    let created = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        create_thread(http, token, parent_id, message_id, &title, minutes),
    )
    .await
    .ok()
    .flatten();
    let verified = async {
        let id = created.as_deref().filter(|id| *id == message_id)?;
        let actual = discord_verified_message_identity(http, token, id, guild).await?;
        if !actual.is_thread
            || actual.session_id != planned
            || actual.context_group.as_deref() != Some(parent_id)
        {
            return None;
        }
        allowed().await
    }
    .await;
    if let Some(policy) = verified {
        let published = crate::channel_routes::commit_local(receipts, parent, || {
            crate::channel_routes::discord_threads::record(receipts, &operation, created.as_deref(), true)
        });
        if published.is_ok()
            && let Some(child) = crate::channel_routes::admit(ctx, "discord", app, &planned, actor)
                .await.filter(|route| parent.same_owner(route))
            && parent.current(ctx).await && child.current(ctx).await
        {
            return Some((created?, planned, child.with_provider_event(Some(message_id.to_owned())), policy));
        }
    }
    // Refuse local inheritance before attempting provider compensation.
    let _ = crate::channel_routes::discord_threads::record(receipts, &operation, Some(message_id), false);
    if (created.is_none() || created.as_deref() == Some(message_id))
        && compensate_discord_thread(http, token, message_id, guild, parent_id, bot, &title).await
    {
        let _ = crate::channel_routes::discord_threads::record_compensated(receipts, &operation, message_id);
    }
    None
}

async fn discord_thread_probe(http: &reqwest::Client, token: &str, thread: &str) -> Option<Option<Value>> {
    let url = format!("{DISCORD_API}/channels/{thread}");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(token, &url);
    let response = http.get(url).header("Authorization", format!("Bot {token}"))
        .timeout(std::time::Duration::from_secs(2)).send().await.ok()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND { return Some(None); }
    Some(Some(response.error_for_status().ok()?.json().await.ok()?))
}

async fn compensate_discord_thread(
    http: &reqwest::Client, token: &str, thread: &str, guild: &str, parent: &str, bot: &str, title: &str,
) -> bool {
    for _ in 0..2 {
        let Some(Some(actual)) = discord_thread_probe(http, token, thread).await else { continue; };
        if actual["id"].as_str() != Some(thread) || actual["guild_id"].as_str() != Some(guild)
            || actual["parent_id"].as_str() != Some(parent) || actual["owner_id"].as_str() != Some(bot)
            || actual["name"].as_str() != Some(title)
            || actual["type"].as_u64().and_then(discord_thread_kind) != Some(true)
        { return false; }
        if actual.pointer("/thread_metadata/archived").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        let url = format!("{DISCORD_API}/channels/{thread}");
        #[cfg(test)]
        let url = crate::test_channel_provider::url(token, &url);
        if let Ok(response) = http.patch(url).header("Authorization", format!("Bot {token}"))
            .json(&json!({"archived": true})).timeout(std::time::Duration::from_secs(2)).send().await
            && response.status().is_success()
            && let Ok(body) = response.json::<Value>().await
            && body["id"].as_str() == Some(thread)
            && body.pointer("/thread_metadata/archived").and_then(Value::as_bool) == Some(true)
        { return true; }
    }
    false
}

async fn create_thread(
    http: &reqwest::Client,
    token: &str,
    channel_id: &str,
    message_id: &str,
    content: &str,
    archive_minutes: u32,
) -> Option<String> {
    let name = discord_thread_name(content);

    let url = format!("{DISCORD_API}/channels/{channel_id}/messages/{message_id}/threads");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(token, &url);
    let resp = http
        .post(url)
        .header("Authorization", format!("Bot {token}"))
        .json(&json!({
            "name": name,
            "auto_archive_duration": archive_minutes
        }))
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        warn!(
            "Discord: failed to create thread ({status}): {}",
            truncate_bytes(&duduclaw_security::credential_detect::mask(&body), 200)
        );
        return None;
    }

    let data: Value = resp.json().await.ok()?;
    let thread_id = data["id"].as_str()?.to_string();
    info!("Discord: created thread {thread_id}");
    Some(thread_id)
}

/// Error type for Discord message send failures, carrying enough context
/// for the caller to emit a structured dashboard event.
#[derive(Debug)]
struct DiscordSendError {
    status: Option<u16>,
    detail: String,
    channel_id: String,
}

impl std::fmt::Display for DiscordSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(code) = self.status {
            write!(f, "HTTP {code}: {}", self.detail)
        } else {
            write!(f, "{}", self.detail)
        }
    }
}

/// Send a message to a Discord channel, handling 2000 char limit.
/// Returns `Ok(())` on success, or `Err(DiscordSendError)` on the first failure.
async fn send_discord_message(
    http: &reqwest::Client,
    token: &str,
    channel_id: &str,
    payload: Value,
) -> Result<(), DiscordSendError> {
    // Check if the payload has plain content that needs splitting
    if let Some(content) = payload["content"].as_str() {
        if content.len() > channel_format::limits::DISCORD_MESSAGE {
            let chunks = split_text(content, channel_format::limits::DISCORD_MESSAGE - 100);
            for chunk in chunks.iter() {
                let msg = json!({ "content": chunk });
                send_raw(http, token, channel_id, &msg).await?;
            }
            return Ok(());
        }
    }

    send_raw(http, token, channel_id, &payload).await
}

async fn send_raw(
    http: &reqwest::Client,
    token: &str,
    channel_id: &str,
    payload: &Value,
) -> Result<(), DiscordSendError> {
    // Components (buttons/selects) are sent as-is — `handle_component_interaction`
    // handles the resulting INTERACTION_CREATE (type 3) callbacks.
    let cleaned = payload.clone();

    let url = format!("{DISCORD_API}/channels/{channel_id}/messages");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(token, &url);
    if !crate::channel_routes::before_transport().await {
        return Err(DiscordSendError { status: None, detail: "channel route changed".into(), channel_id: channel_id.into() });
    }
    match http
        .post(&url)
        .header("Authorization", format!("Bot {token}"))
        .json(&cleaned)
        .send()
        .await
    {
        Ok(resp) if !resp.status().is_success() => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail = truncate_bytes(&duduclaw_security::credential_detect::mask(&body), 200).to_string();

            // Retry without message_reference when Discord reports a cross-channel
            // reference error.  This can happen when gateway channel metadata is
            // stale (e.g. thread detection missed), or during the first message
            // after a reconnect when channel state hasn't fully propagated.
            if status.as_u16() == 400 && detail.contains("REPLIES_CANNOT_REFERENCE_OTHER_CHANNEL") {
                warn!(
                    "Discord: cross-channel message_reference detected — retrying without reference"
                );
                let mut fallback = cleaned.clone();
                if let Some(obj) = fallback.as_object_mut() {
                    obj.remove("message_reference");
                }
                if !crate::channel_routes::before_transport().await {
                    return Err(DiscordSendError { status: None, detail: "channel route changed".into(), channel_id: channel_id.into() });
                }
                match http
                    .post(&url)
                    .header("Authorization", format!("Bot {token}"))
                    .json(&fallback)
                    .send()
                    .await
                {
                    Ok(r2) if r2.status().is_success() => {
                        info!("Discord: retry without message_reference succeeded");
                        let receipt = r2.json::<Value>().await.ok();
                        crate::channel_reply::group_buffer::delivered(&crate::channel_reply::group_buffer::payload_text(&fallback), receipt.as_ref().and_then(|v| v.get("id")).and_then(|v| v.as_str())).await;
                        return Ok(());
                    }
                    Ok(r2) => {
                        let s2 = r2.status();
                        let b2 = r2.text().await.unwrap_or_default();
                        let d2 = truncate_bytes(&duduclaw_security::credential_detect::mask(&b2), 200).to_string();
                        error!("Discord send failed on retry ({s2}): {d2}");
                        return Err(DiscordSendError {
                            status: Some(s2.as_u16()),
                            detail: d2,
                            channel_id: channel_id.to_string(),
                        });
                    }
                    Err(e2) => {
                        error!("Discord send error on retry: {e2}");
                        return Err(DiscordSendError {
                            status: None,
                            detail: e2.to_string(),
                            channel_id: channel_id.to_string(),
                        });
                    }
                }
            }

            error!("Discord send failed ({status}): {detail}");
            Err(DiscordSendError {
                status: Some(status.as_u16()),
                detail,
                channel_id: channel_id.to_string(),
            })
        }
        Err(e) => {
            error!("Discord send error: {e}");
            Err(DiscordSendError {
                status: None,
                detail: e.to_string(),
                channel_id: channel_id.to_string(),
            })
        }
        Ok(resp) => {
            let receipt = resp.json::<Value>().await.ok();
            crate::channel_reply::group_buffer::delivered(&crate::channel_reply::group_buffer::payload_text(&cleaned), receipt.as_ref().and_then(|v| v.get("id")).and_then(|v| v.as_str())).await;
            Ok(())
        },
    }
}

// ── Interaction handling (Slash Commands + Buttons) ──────────

async fn handle_interaction(
    data: &Value,
    bot_id: &str,
    app_id: &str,
    http: &reqwest::Client,
    token: &str,
    ctx: &Arc<ReplyContext>,
    agent_name: Option<&str>,
) {
    let interaction_type = data["type"].as_u64().unwrap_or(0);
    let interaction_id = data["id"].as_str().unwrap_or("");
    let interaction_token = data["token"].as_str().unwrap_or("");

    match interaction_type {
        // Application Command (slash command)
        2 => {
            handle_slash_command(
                data,
                interaction_id,
                interaction_token,
                bot_id,
                app_id,
                http,
                token,
                ctx,
                agent_name,
            )
            .await;
        }
        // Message Component (button = component type 2, select menu = type 3)
        3 => {
            handle_component_interaction(
                data,
                interaction_id,
                interaction_token,
                app_id,
                http,
                ctx,
                agent_name,
            )
            .await;
        }
        _ => {
            debug!("Discord: unhandled interaction type {interaction_type}");
        }
    }
}

/// The official channel types share one classification across decision lanes.
fn discord_thread_kind(channel_type: u64) -> Option<bool> {
    match channel_type {
        10 | 11 | 12 => Some(true),
        0 | 1 | 2 | 3 | 4 | 5 | 13 | 14 | 15 | 16 => Some(false),
        _ => None,
    }
}
/// Upper bound on one attachment download for an ordinary message (F5-C).
const DISCORD_ATTACHMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Lane for an INTERACTION_CREATE: the decision pool only for a decision
/// button whose presser passes the channel access check, with the same
/// identity and scope the decision router uses (F5-C, review F4-M1). Any
/// other interaction, or a refused presser, waits for an ordinary permit and
/// is then refused by the router itself.
async fn discord_interaction_lane(
    ctx: &Arc<ReplyContext>,
    app_id: &str,
    data: &Value,
) -> crate::channel_decision_route::DiscordLane {
    use crate::channel_decision_route::DiscordLane;
    if DiscordLane::for_interaction(data) != DiscordLane::Decision {
        return DiscordLane::General;
    }
    let presser = data["user"]["id"]
        .as_str()
        .or_else(|| data["member"]["user"]["id"].as_str())
        .unwrap_or("");
    let context = crate::approval::DecisionContext {
        channel: "discord".into(),
        account_id: app_id.into(),
        conversation_id: data["channel_id"].as_str().unwrap_or("").into(),
        principal_id: presser.into(),
    };
    let session = discord_component_session(data);
    let scope = crate::decision_notify::DecisionAccessScope {
        channel_id: data["guild_id"]
            .as_str()
            .and_then(|_| data["channel_id"].as_str()),
        guild_id: data["guild_id"].as_str(),
        session_id: Some(&session),
    };
    match crate::decision_notify::check_trusted_decision_access(ctx, &context, scope, "").await {
        Ok(()) => DiscordLane::Decision,
        Err(_) => DiscordLane::General,
    }
}

/// Counts attachment downloads per bot token, so tests can prove a decision
/// message never downloads one.
#[cfg(test)]
pub(crate) mod attachment_download_probe {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    fn counts() -> &'static Mutex<HashMap<String, usize>> {
        static COUNTS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
        COUNTS.get_or_init(Default::default)
    }
    pub(crate) fn record(token: &str) {
        *counts().lock().unwrap().entry(token.into()).or_default() += 1;
    }
    pub(crate) fn count(token: &str) -> usize {
        counts().lock().unwrap().get(token).copied().unwrap_or(0)
    }
}

/// Outbound route proofs identify the application, never a token or the
/// employee selected by a generic notification fallback.
pub(crate) async fn application_for_token(http: &reqwest::Client, token: &str) -> Option<String> {
    let url = format!("{DISCORD_API}/applications/@me");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(token, &url);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let response = http.get(url).header("Authorization", format!("Bot {token}"))
            .send_authorized().await.ok()?.error_for_status().ok()?;
        let body = response.json::<Value>().await.ok()?;
        body["id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned)
    }).await.ok().flatten()
}

async fn discord_private_mail_chat(http: &reqwest::Client, token: &str, channel_id: &str) -> bool {
    let url = format!("{DISCORD_API}/channels/{channel_id}");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(token, &url);
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        http.get(url).header("Authorization", format!("Bot {token}"))
            .send().await?.error_for_status()?.json::<Value>().await
    }).await;
    matches!(result, Ok(Ok(channel)) if channel["id"].as_str() == Some(channel_id)
        && channel["type"].as_u64() == Some(1) && channel["guild_id"].is_null())
}

fn discord_bound_text(text: &str) -> bool {
    crate::channel_decision_route::is_strict_decision(text)
}
struct DiscordCurrentChannel {
    can_start_thread: bool,
    session_id: String,
    is_thread: bool,
    // A thread's verified parent is its group-context owner. A missing
    // parent disables context capture without changing normal reply routing.
    context_group: Option<String>,
}
async fn discord_verified_message_identity(
    http: &reqwest::Client,
    token: &str,
    channel_id: &str,
    guild_id: &str,
) -> Option<DiscordCurrentChannel> {
    if channel_id.is_empty() {
        return None;
    }
    // Official absence of guild_id identifies a DM in the authenticated
    // gateway envelope; it is not a client-supplied bypass flag.
    if guild_id.is_empty() {
        return Some(DiscordCurrentChannel {
            can_start_thread: false,
            session_id: format!("discord:{channel_id}"),
            is_thread: false,
            context_group: None,
        });
    }
    let url = format!("{DISCORD_API}/channels/{channel_id}");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(token, &url);
    let response = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let response = http
            .get(url)
            .header("Authorization", format!("Bot {token}"))
            .send()
            .await?;
        response.error_for_status()?.json::<Value>().await
    })
    .await;
    let Ok(Ok(channel)) = response else {
        return None;
    };
    if channel["id"].as_str() != Some(channel_id) || channel["guild_id"].as_str() != Some(guild_id)
    {
        return None;
    }
    let is_thread = discord_thread_kind(channel["type"].as_u64()?)?;
    Some(DiscordCurrentChannel {
        can_start_thread: matches!(channel["type"].as_u64(), Some(0 | 5)),
        session_id: if is_thread {
            format!("discord:thread:{channel_id}")
        } else {
            format!("discord:{channel_id}")
        },
        is_thread,
        context_group: discord_context_group(&channel, channel_id, is_thread),
    })
}

fn discord_context_group(channel: &Value, channel_id: &str, is_thread: bool) -> Option<String> {
    if is_thread {
        channel.get("parent_id").and_then(Value::as_str)
            .filter(|id| !id.is_empty()).map(str::to_owned)
    } else {
        Some(channel_id.to_owned())
    }
}

/// Resolve only platform-provided channel metadata; missing type must never
/// turn a thread into a base-channel allowlist subject.
fn discord_component_session(data: &Value) -> String {
    let channel_id = data["channel_id"].as_str().unwrap_or("");
    let channel = &data["channel"];
    if channel_id.is_empty()
        || channel["id"].as_str() != Some(channel_id)
        || channel["guild_id"]
            .as_str()
            .is_some_and(|guild| Some(guild) != data["guild_id"].as_str())
    {
        return String::new();
    }
    match channel["type"].as_u64().and_then(discord_thread_kind) {
        Some(true) => format!("discord:thread:{channel_id}"),
        Some(false) => format!("discord:{channel_id}"),
        _ => String::new(),
    }
}

/// Handle a message-component interaction (buttons / select menus).
///
/// `custom_id` format: `duduclaw:{action}[:{payload}]` where the payload may
/// itself contain `:` (session ids like `discord:thread:{id}`), so we split
/// at most 3 times.
async fn handle_component_interaction(
    data: &Value,
    interaction_id: &str,
    interaction_token: &str,
    app_id: &str,
    http: &reqwest::Client,
    ctx: &Arc<ReplyContext>,
    agent_name: Option<&str>,
) {
    let cdata = match data.get("data") {
        Some(d) => d,
        None => return,
    };
    let custom_id = cdata["custom_id"].as_str().unwrap_or("");
    let guild_id = data["guild_id"].as_str().unwrap_or("");

    // Every non-decision component (goal-intent, new conversation, agent
    // menu / select) passes the DuDuClaw access policy on the real presser
    // first; MANAGE_GUILD checks below only narrow it further. Decision
    // buttons keep their own trusted authorization path.
    let routed_control = custom_id.starts_with("gintent:")
        || custom_id.split(':').nth(1) == Some("new_session");
    let presser = data["member"]["user"]["id"]
        .as_str()
        .or_else(|| data["user"]["id"].as_str())
        .unwrap_or("");
    let channel_id = data["channel_id"].as_str().unwrap_or("");
    if !routed_control && crate::decision_action::parse(custom_id).is_none() {
        if let Some(reply) =
            discord_interaction_gate(ctx, app_id, guild_id, channel_id, presser, "").await
        {
            if reply.is_empty() {
                send_interaction_response(http, interaction_id, interaction_token, 6, None).await;
            } else {
                send_interaction_response(http, interaction_id, interaction_token, 4,
                    Some(json!({ "content": reply, "flags": 64 }))).await;
            }
            return;
        }
    }

    if let Some((choice, nonce)) = crate::goal_intent::parse_gintent_action(custom_id) {
        let sender = data["member"]["user"]["id"].as_str()
            .or_else(|| data["user"]["id"].as_str()).unwrap_or("");
        let channel_id = data["channel_id"].as_str().unwrap_or("");
        let session = discord_component_session(data);
        let route = crate::channel_routes::admit(ctx, "discord", app_id, &session, sender).await;
        let Some(route) = route.filter(|route| agent_name.is_none_or(|agent| agent == route.agent()))
        else {
            send_interaction_response(http, interaction_id, interaction_token, 6, None).await;
            return;
        };
        let parent = data["channel"]["parent_id"].as_str().filter(|parent| {
            crate::channel_routes::discord_threads::verified_source(
                &ctx.home_dir, &route, parent, guild_id,
            )
        }).map(str::to_owned);
        let status = crate::channel_routes::TurnStatus::new(
            ctx.clone(), Some(route.clone()), &session, sender,
            Some(StatusAccess::new(app_id, channel_id, sender, guild_id, parent)),
        ).await;
        let defer = status.transport(send_interaction_response(
            http, interaction_id, interaction_token, 5, None,
        ));
        let Some(outcome) = crate::goal_intent::handle_routed_discord_button(
            ctx, &route.session_id(), &nonce, choice, status.clone(), defer,
        ).await else {
            send_interaction_response(http, interaction_id, interaction_token, 6, None).await;
            return;
        };
        let payload = channel_format::to_discord_message(&outcome, None, false);
        status.transport(edit_interaction_response(
            http, app_id, interaction_token, &payload, &ctx.home_dir,
        )).await;
        return;
    }

    let mut parts = custom_id.splitn(3, ':');
    let ns = parts.next().unwrap_or("");
    let action = parts.next().unwrap_or("");
    let payload = parts.next().unwrap_or("");
    if ns != "duduclaw" {
        debug!("Discord: ignoring non-duduclaw component: {custom_id}");
        return;
    }

    // Ephemeral confirmation helper (flags 64 = only the presser sees it).
    let ephemeral = |msg: String| json!({ "content": msg, "flags": 64 });

    // Decision buttons — every "a human must decide this" card, whichever
    // store backs it. Routed by whether the id decodes as a decision action,
    // which covers both the unified `decide` marker and every card pushed
    // before that marker existed. DM interactions carry the user at `user`,
    // guild interactions at `member.user`.
    if crate::decision_action::parse(custom_id).is_some() {
        let discord_uid = data["user"]["id"]
            .as_str()
            .or_else(|| data["member"]["user"]["id"].as_str())
            .unwrap_or("");
        let access = Arc::new(DiscordDecisionReplyAccess {
            ctx: ctx.clone(),
            context: crate::approval::DecisionContext {
                channel: "discord".into(),
                account_id: app_id.into(),
                conversation_id: channel_id.into(),
                principal_id: discord_uid.into(),
            },
            guild: data["guild_id"].as_str().map(str::to_owned),
            session: discord_component_session(data),
        });
        let outcome = if discord_uid.is_empty() {
            Some(Err("無法識別點擊者身分".to_string()))
        } else {
            crate::decision_notify::route_verified_bound_press(
                ctx,
                &access.context,
                custom_id,
                access.scope(),
                &crate::approval::chat_admin::press::PressOrigin {
                    message_id: data["message"]["id"].as_str().map(str::to_owned),
                    private: data["guild_id"].is_null() && data["channel"]["type"].as_u64() == Some(1),
                    account: crate::chat_link_intercept::account_label("discord", agent_name),
                    dm: channel_id.into(),
                },
            )
            .await.map(crate::approval::chat_admin::press::PressOutcome::into_reply)
        };
        // The decision path retires the persistent card separately. Fence
        // only callbacks carrying the outcome; fixed acknowledgements carry
        // no data from the card or decision store.
        let content = match outcome {
            Some(Ok(message)) => Ok(message),
            Some(Err(_)) if discord_uid.is_empty() => Err("⚠️ 無法識別點擊者身分"),
            Some(Err(error)) if access.current().await => Ok(format!("⚠️ {error}")),
            Some(Err(_)) => Err("⚠️ 無法回覆此決定動作"),
            None => Err("⚠️ 無效的決定動作"),
        };
        match content {
            Ok(content) => {
                crate::channel_routes::check_transport(
                    access,
                    send_interaction_response(
                        http,
                        interaction_id,
                        interaction_token,
                        4,
                        Some(ephemeral(content)),
                    ),
                )
                .await;
            }
            Err(fixed) => {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(ephemeral(fixed.to_string())),
                )
                .await;
            }
        }
        return;
    }

    match action {
        "new_session" => {
            let channel = data["channel_id"].as_str().unwrap_or("");
            let sender = data["member"]["user"]["id"].as_str()
                .or_else(|| data["user"]["id"].as_str()).unwrap_or("");
            let session = discord_component_session(data);
            let parent = data["channel"]["parent_id"].as_str().map(str::to_owned);
            let shared = !guild_id.is_empty() || data["channel"]["type"].as_u64() != Some(1);
            let route = RoutedInteraction::admit(
                ctx, StatusAccess::new(app_id, channel, sender, guild_id, parent),
                session, agent_name, shared,
            ).await;
            if let Some(route) = route
                && let Some(message) = route.reset(payload).await
            {
                crate::channel_routes::check_transport(route, send_interaction_response(
                    http, interaction_id, interaction_token, 4, Some(ephemeral(message.into())),
                )).await;
            } else {
                send_interaction_response(http, interaction_id, interaction_token, 6, None).await;
            }
        }
        "agent_menu" => {
            let agents = if has_manage_guild_permission(data) {
                agent_selection::allowed_choices(ctx, guild_id).await
            } else { vec![] };
            if agents.is_empty() {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(ephemeral(agent_selection::CHOICES_UNAVAILABLE.to_string())),
                )
                .await;
                return;
            }
            let access = DiscordManagementAccess::new(ctx, app_id, guild_id, channel_id, presser);
            let menu = channel_format::discord_agent_select_menu(&agents);
            crate::channel_routes::check_transport(access, send_interaction_response(
                http,
                interaction_id,
                interaction_token,
                4,
                Some(json!({
                    "content": "選擇此伺服器的 AI 員工偏好。儲存後，目前的對話路由維持原設定。",
                    "components": [menu],
                    "flags": 64
                })),
            )).await;
        }
        "agent_select" => {
            let selected = cdata["values"]
                .as_array()
                .and_then(|v| v.first())
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if guild_id.is_empty() {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(ephemeral("❌ 只能在伺服器中設定 AI 員工偏好".to_string())),
                )
                .await;
                return;
            }
            if !has_manage_guild_permission(data) {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(ephemeral(
                        "❌ 需要「管理伺服器」權限才能設定 AI 員工偏好".to_string(),
                    )),
                )
                .await;
                return;
            }
            let access = DiscordManagementAccess::new(ctx, app_id, guild_id, channel_id, presser);
            if !access.current().await {
                return;
            }
            let message = agent_selection::save_guild_preference(ctx, guild_id, selected).await;
            crate::channel_routes::check_transport(access, send_interaction_response(
                http, interaction_id, interaction_token, 4, Some(ephemeral(message)),
            )).await;
        }
        // Legacy button on messages sent before v1.36 (Discord replies have
        // no voice mode) — acknowledge honestly instead of silently dropping.
        "voice_toggle" => {
            send_interaction_response(
                http,
                interaction_id,
                interaction_token,
                4,
                Some(ephemeral("ℹ️ Discord 尚不支援語音回覆模式".to_string())),
            )
            .await;
        }
        _ => {
            send_interaction_response(
                http,
                interaction_id,
                interaction_token,
                4,
                Some(ephemeral("未知的按鈕動作".to_string())),
            )
            .await;
        }
    }
}

/// The access verdict for one slash command or component press, before
/// dispatch. `None` = may run; `Some("")` = silence (blocked, or the policy
/// could not be read/parsed); `Some(text)` = ephemeral reply (guild not
/// authorised, pairing hint, `/pair` verdict). Reads the trusted guild /
/// channel / user policy once, fail-closed.
pub(crate) async fn discord_interaction_gate(
    ctx: &ReplyContext,
    app_id: &str,
    guild_id: &str,
    channel_id: &str,
    invoker: &str,
    text: &str,
) -> Option<String> {
    // Guild whitelist applies to slash commands too.
    if !guild_id.is_empty()
        && !ctx
            .channel_settings
            .is_guild_allowed("discord", guild_id)
            .await
    {
        let product = crate::distributor_brand::channel_name();
        return Some(format!("❌ 此伺服器未被授權使用 {product}"));
    }
    let session_id = format!("discord:{channel_id}");
    let access = match crate::decision_notify::read_trusted_channel_access(
        ctx,
        &crate::approval::DecisionContext {
            channel: "discord".into(),
            account_id: app_id.into(),
            conversation_id: channel_id.into(),
            principal_id: invoker.into(),
        },
        crate::decision_notify::DecisionAccessScope {
            channel_id: (!guild_id.is_empty()).then_some(channel_id),
            guild_id: (!guild_id.is_empty()).then_some(guild_id),
            session_id: Some(&session_id),
        },
    )
    .await
    {
        Ok(policy) => policy,
        Err(_) => {
            crate::channel_reply::record_silent_reply(
                &ctx.home_dir,
                &session_id,
                invoker,
                "silent_by_design: access_policy_unavailable",
            );
            return Some(String::new());
        }
    };
    crate::channel_reply::check_command_access_with_policy(ctx, &session_id, invoker, text, &access)
        .await
}

struct DiscordDecisionReplyAccess {
    ctx: Arc<ReplyContext>,
    context: crate::approval::DecisionContext,
    guild: Option<String>,
    session: String,
}

impl DiscordDecisionReplyAccess {
    fn scope(&self) -> crate::decision_notify::DecisionAccessScope<'_> {
        crate::decision_notify::DecisionAccessScope {
            channel_id: self
                .guild
                .as_ref()
                .map(|_| self.context.conversation_id.as_str()),
            guild_id: self.guild.as_deref(),
            session_id: Some(&self.session),
        }
    }

    async fn current(&self) -> bool {
        crate::decision_notify::check_trusted_decision_access(
            &self.ctx,
            &self.context,
            self.scope(),
            "",
        )
        .await
        .is_ok()
    }
}

#[async_trait::async_trait]
impl crate::channel_routes::LiveTransportCheck for DiscordDecisionReplyAccess {
    async fn valid(&self) -> bool {
        self.current().await
    }
}

/// Guild preferences use the interaction's verified actor and guild policy.
struct DiscordManagementAccess {
    ctx: Arc<ReplyContext>,
    app: String,
    guild: String,
    channel: String,
    actor: String,
}

impl DiscordManagementAccess {
    fn new(ctx: &Arc<ReplyContext>, app: &str, guild: &str, channel: &str, actor: &str) -> Arc<Self> {
        Arc::new(Self {
            ctx: ctx.clone(),
            app: app.into(),
            guild: guild.into(),
            channel: channel.into(),
            actor: actor.into(),
        })
    }

    async fn current(&self) -> bool {
        !self.app.is_empty()
            && !self.guild.is_empty()
            && !self.channel.is_empty()
            && !self.actor.is_empty()
            && discord_interaction_gate(
                &self.ctx, &self.app, &self.guild, &self.channel, &self.actor, "",
            ).await.is_none()
    }
}

#[async_trait::async_trait]
impl crate::channel_routes::LiveTransportCheck for DiscordManagementAccess {
    async fn valid(&self) -> bool {
        self.current().await
    }
}

// Without an admitted route, only the verified child can authorize a setup notice.
struct AskSetupNoticeAccess {
    ctx: Arc<ReplyContext>,
    access: StatusAccess,
    session: String,
}

#[async_trait::async_trait]
impl crate::channel_routes::LiveTransportCheck for AskSetupNoticeAccess {
    async fn valid(&self) -> bool {
        let guild = (!self.access.guild.is_empty()).then_some(self.access.guild.as_str());
        crate::decision_notify::check_trusted_decision_access(
            &self.ctx,
            &self.access.context,
            crate::decision_notify::DecisionAccessScope {
                channel_id: guild.map(|_| self.access.context.conversation_id.as_str()),
                guild_id: guild,
                session_id: Some(&self.session),
            },
            "",
        ).await.is_ok()
    }
}

/// Check if the member has MANAGE_GUILD permission (bit 5).
fn has_manage_guild_permission(data: &Value) -> bool {
    const MANAGE_GUILD: u64 = 1 << 5;
    data["member"]["permissions"]
        .as_str()
        .and_then(|p| p.parse::<u64>().ok())
        .map(|p| p & MANAGE_GUILD != 0)
        .unwrap_or(false)
}

async fn handle_slash_command(
    data: &Value,
    interaction_id: &str,
    interaction_token: &str,
    _bot_id: &str,
    app_id: &str,
    http: &reqwest::Client,
    bot_token: &str,
    ctx: &Arc<ReplyContext>,
    agent_name: Option<&str>,
) {
    let cmd_data = match data.get("data") {
        Some(d) => d,
        None => return,
    };
    let cmd_name = cmd_data["name"].as_str().unwrap_or("");
    let guild_id = data["guild_id"].as_str().unwrap_or("");
    let channel_id = data["channel_id"].as_str().unwrap_or("");
    let user = data
        .get("member")
        .and_then(|m| m.get("user"))
        .or_else(|| data.get("user"));
    let user_id = user.and_then(|u| u["id"].as_str()).unwrap_or("unknown");
    let username = user
        .and_then(|u| u["username"].as_str())
        .unwrap_or("someone");

    info!("Discord /{cmd_name} from [{username}] guild:{guild_id}");

    // Every slash command passes the DuDuClaw access policy on the real
    // invoking user BEFORE dispatch. Discord permissions (MANAGE_GUILD for
    // /config and /agent) are an additional restriction checked later; they
    // never replace this gate.
    let ask_prompt = cmd_data["options"]
        .as_array()
        .and_then(|opts| opts.first())
        .and_then(|o| o["value"].as_str())
        .unwrap_or("");
    let gate_text = if cmd_name == "ask" { ask_prompt } else { "" };
    let invoker = user.and_then(|u| u["id"].as_str()).unwrap_or("");
    let session_subcommand = cmd_data["options"].as_array().and_then(|options| options.first())
        .and_then(|option| option["name"].as_str()).unwrap_or("info");
    let routed_control = matches!(cmd_name, "ask" | "status")
        || (cmd_name == "session" && session_subcommand == "reset");
    if !routed_control
        && let Some(reply) =
            discord_interaction_gate(ctx, app_id, guild_id, channel_id, invoker, gate_text).await
    {
        if !reply.is_empty() {
            send_interaction_response(http, interaction_id, interaction_token, 4,
                Some(json!({"content": reply, "flags": 64}))).await;
        }
        return;
    }

    match cmd_name {
        "ask" => {
            use crate::channel_routes::LiveTransportCheck;

            let Some(identity) = discord_verified_message_identity(
                http, bot_token, channel_id, guild_id,
            ).await else { return; };
            let parent = if identity.is_thread { identity.context_group } else { None };
            let Some(access) = RoutedInteraction::admit(
                ctx, StatusAccess::new(app_id, channel_id, invoker, guild_id, parent),
                identity.session_id.clone(), agent_name, true,
            ).await else {
                let notice = Arc::new(AskSetupNoticeAccess {
                    ctx: ctx.clone(),
                    access: StatusAccess::new(app_id, channel_id, invoker, guild_id, None),
                    session: identity.session_id,
                });
                if notice.valid().await {
                    crate::channel_routes::check_transport(notice, send_interaction_response(
                        http, interaction_id, interaction_token, 4, Some(json!({
                            "content": crate::channel_routes::SETUP_NOTICE,
                            "flags": 64,
                        })),
                    )).await;
                }
                return;
            };
            let admission = &access.admission;
            let session_id = access.session.as_str();
            if !access.valid().await {
                return;
            }
            let Some(policy) = access.access.read(ctx, admission, session_id).await else { return; };
            if crate::channel_reply::check_command_access_with_policy(
                ctx, session_id, invoker, gate_text, &policy,
            ).await.is_some() {
                return;
            }
            if let Some(direct) = crate::channel_reply::route_request::decide(
                ctx, admission, session_id, ask_prompt, agent_name,
            ).await {
                let reply = crate::channel_reply::route_request::reply(
                    ctx, admission, session_id, invoker, direct,
                ).await;
                if !reply.text.is_empty() {
                    crate::channel_routes::check_transport(access.clone(),
                        crate::channel_routes::transport(Some(&reply), send_interaction_response(
                        http, interaction_id, interaction_token, 4, Some(json!({
                            "content": reply.text, "flags": 64, "allowed_mentions": {"parse": []},
                        })),
                    ))).await;
                }
                return;
            }
            let accepted = crate::channel_routes::check_transport(
                access.clone(), send_interaction_response(http, interaction_id, interaction_token, 5, None),
            ).await;
            if !accepted || !access.valid().await {
                return;
            }
            let Some(policy) = access.access.read(ctx, admission, session_id).await else { return; };
            let turn_status = crate::channel_routes::TurnStatus::new(
                ctx.clone(), Some(admission.clone()), session_id, invoker, Some(access.access.clone()),
            ).await;
            let target = crate::approval::TrustedReplyTarget::new(
                access.access.context.clone(), bot_token.to_owned(), channel_id.to_owned(), None,
            ).map(|target| target.with_user_access_policy(policy));
            let model_status = turn_status.clone();
            let guarded = duduclaw_core::autonomy_handoff::scope_foreground_model_check(
                move || {
                    let model_status = model_status.clone();
                    Box::pin(async move {
                        if model_status.valid().await {
                            Ok(())
                        } else {
                            Err("Discord /ask route changed before model handoff".into())
                        }
                    })
                },
                turn_status.scope(crate::channel_routes::guarded(
                    ctx, Some(admission), app_id,
                    crate::approval::scope_trusted_reply(
                        target,
                        crate::interactive_activity::human_turn_scope(
                            &ctx.home_dir,
                            build_guarded_reply_for_agent(ask_prompt, ctx, admission.agent(), session_id, user_id, None),
                        ),
                    ),
                )),
            ).await;

            let display_name = guarded.answered_by.as_ref().map(|who| who.display_name.clone());

            let mut payload =
                channel_format::to_discord_message(&guarded.text, display_name.as_deref(), false);
            if crate::goal_intent::reply_has_confirmation_menu(&guarded.text)
                && let Some(nonce) = crate::goal_intent::discord_button_nonce(&admission.session_id(), &turn_status)
            {
                payload["components"] = json!([channel_format::discord_gintent_buttons(
                    nonce, crate::trigger_route::texts::lang_for(&ctx.home_dir),
                )]);
            }
            if guarded.still_valid().await {
                crate::channel_routes::check_transport(access,
                    crate::channel_routes::transport(Some(&guarded),
                        edit_interaction_response(http, app_id, interaction_token, &payload, &ctx.home_dir),
                    ),
                ).await;
            }
        }

        "status" => {
            use crate::channel_routes::LiveTransportCheck;

            let Some(identity) = discord_verified_message_identity(
                http, bot_token, channel_id, guild_id,
            ).await else { return; };
            let parent = if identity.is_thread { identity.context_group } else { None };
            let Some(route) = RoutedInteraction::admit(
                ctx, StatusAccess::new(app_id, channel_id, invoker, guild_id, parent),
                identity.session_id, agent_name, true,
            ).await else {
                send_interaction_response(http, interaction_id, interaction_token, 4,
                    Some(json!({"content": crate::channel_routes::SETUP_NOTICE, "flags": 64}))).await;
                return;
            };
            if !route.valid().await {
                return;
            }
            let agent_info = {
                let registry = ctx.registry.read().await;
                let Some(agent) = registry.get(route.admission.agent()) else { return; };
                format!(
                    "**Agent**: {} ({})\n**Model**: {}",
                    agent.config.agent.display_name, agent.config.agent.name, agent.config.model.preferred,
                )
            };

            let settings = &ctx.channel_settings;
            let scope = if guild_id.is_empty() { "dm" } else { guild_id };
            let mention_only = settings
                .get_bool("discord", scope, keys::MENTION_ONLY, false)
                .await;
            let auto_thread = settings
                .get_bool("discord", scope, keys::AUTO_THREAD, false)
                .await;

            let status_text = format!(
                "{agent_info}\n\n**Guild Settings**:\n\
                 Mention Only: {}\n\
                 Auto Thread: {}",
                if mention_only { "✅" } else { "❌" },
                if auto_thread { "✅" } else { "❌" },
            );

            let product = crate::distributor_brand::product_name().replace('@', "@\u{200b}");
            let embed = json!({
                "flags": 64,
                "embeds": [{
                    "title": format!("{product} Status"),
                    "description": status_text,
                    "color": crate::channel_format::DUDUCLAW_COLOR,
                    "footer": { "text": product }
                }]
            });
            crate::channel_routes::check_transport(route, send_interaction_response(
                http, interaction_id, interaction_token, 4, Some(embed),
            )).await;
        }

        "config" => {
            // DMs cannot modify config (would affect global scope)
            if guild_id.is_empty() {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(json!({"content": "❌ /config 只能在伺服器中使用", "flags": 64})),
                )
                .await;
                return;
            }
            // Server-side permission check: require MANAGE_GUILD
            if !has_manage_guild_permission(data) {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(json!({"content": "❌ 需要「管理伺服器」權限才能修改設定", "flags": 64})),
                )
                .await;
                return;
            }

            let sub = cmd_data["options"].as_array().and_then(|opts| opts.first());

            let sub_name = sub.and_then(|s| s["name"].as_str()).unwrap_or("");
            let scope = guild_id;
            let access = DiscordManagementAccess::new(ctx, app_id, guild_id, channel_id, invoker);
            if !access.current().await {
                return;
            }

            match sub_name {
                "mention_only" => {
                    let enabled = sub
                        .and_then(|s| s["options"].as_array())
                        .and_then(|opts| opts.first())
                        .and_then(|o| o["value"].as_bool())
                        .unwrap_or(false);

                    let _ = ctx
                        .channel_settings
                        .set(
                            "discord",
                            scope,
                            keys::MENTION_ONLY,
                            if enabled { "true" } else { "false" },
                        )
                        .await;

                    let msg = format!(
                        "Mention-only mode: **{}**",
                        if enabled {
                            "Enabled ✅"
                        } else {
                            "Disabled ❌"
                        }
                    );
                    crate::channel_routes::check_transport(access, send_interaction_response(
                        http, interaction_id, interaction_token, 4,
                        Some(json!({"content": msg, "flags": 64})),
                    )).await;
                }
                "auto_thread" => {
                    let enabled = sub
                        .and_then(|s| s["options"].as_array())
                        .and_then(|opts| opts.first())
                        .and_then(|o| o["value"].as_bool())
                        .unwrap_or(false);

                    let _ = ctx
                        .channel_settings
                        .set(
                            "discord",
                            scope,
                            keys::AUTO_THREAD,
                            if enabled { "true" } else { "false" },
                        )
                        .await;

                    let msg = format!(
                        "Auto-thread mode: **{}**",
                        if enabled {
                            "Enabled ✅"
                        } else {
                            "Disabled ❌"
                        }
                    );
                    crate::channel_routes::check_transport(access, send_interaction_response(
                        http, interaction_id, interaction_token, 4,
                        Some(json!({"content": msg, "flags": 64})),
                    )).await;
                }
                "show" => {
                    let all = ctx.channel_settings.get_all("discord", scope).await;
                    let text = if all.is_empty() {
                        "No custom settings configured. Using defaults.".to_string()
                    } else {
                        all.iter()
                            .map(|(k, v)| format!("`{k}`: {v}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    crate::channel_routes::check_transport(access, send_interaction_response(
                        http, interaction_id, interaction_token, 4,
                        Some(json!({"content": text, "flags": 64})),
                    )).await;
                }
                _ => {
                    send_interaction_response(
                        http,
                        interaction_id,
                        interaction_token,
                        4,
                        Some(json!({"content": "Unknown subcommand", "flags": 64})),
                    )
                    .await;
                }
            }
        }

        "session" => {
            match session_subcommand {
                "info" => {
                    let Some(identity) = discord_verified_message_identity(
                        http, bot_token, channel_id, guild_id,
                    ).await else { return; };
                    let Some(route) = crate::channel_routes::admit(
                        ctx, "discord", app_id, &identity.session_id, invoker,
                    ).await else {
                        send_interaction_response(
                            http, interaction_id, interaction_token, 4,
                            Some(json!({"content": crate::channel_routes::SETUP_NOTICE, "flags": 64})),
                        ).await;
                        return;
                    };
                    let Ok(Some((generation, tokens, last_active))) =
                        ctx.session_manager.existing_routed_session_status(&route).await
                    else {
                        send_interaction_response(
                            http, interaction_id, interaction_token, 4,
                            Some(json!({"content": "No active session.", "flags": 64})),
                        ).await;
                        return;
                    };
                    let status = crate::channel_routes::TurnStatus::new(
                        ctx.clone(), Some(route.clone()), &identity.session_id, invoker,
                        Some(StatusAccess {
                            context: crate::approval::DecisionContext {
                                channel: "discord".into(),
                                account_id: app_id.into(),
                                conversation_id: channel_id.into(),
                                principal_id: invoker.into(),
                            },
                            guild: guild_id.into(),
                            parent: None,
                        }),
                    ).await;
                    let exact_session = route.session_id();
                    status.scope(async {
                        crate::channel_routes::bind_turn_status(&route, &exact_session, &generation);
                    }).await;
                    let info = format!(
                        "**Session**: `{exact_session}`\n**Tokens**: {tokens}\n**Last Active**: {last_active}",
                    );
                    status.transport(send_interaction_response(
                        http, interaction_id, interaction_token, 4,
                        Some(json!({"content": info, "flags": 64})),
                    )).await;
                }
                "reset" => {
                    let Some(identity) = discord_verified_message_identity(
                        http, bot_token, channel_id, guild_id,
                    ).await else { return; };
                    let private = guild_id.is_empty()
                        && discord_private_mail_chat(http, bot_token, channel_id).await;
                    let parent = if identity.is_thread { identity.context_group } else { None };
                    let Some(route) = RoutedInteraction::admit(
                        ctx, StatusAccess::new(app_id, channel_id, invoker, guild_id, parent),
                        identity.session_id, agent_name, !private,
                    ).await else {
                        send_interaction_response(http, interaction_id, interaction_token, 4,
                            Some(json!({"content": crate::channel_routes::SETUP_NOTICE, "flags": 64}))).await;
                        return;
                    };
                    if let Some(message) = route.reset("").await {
                        crate::channel_routes::check_transport(route, send_interaction_response(
                            http, interaction_id, interaction_token, 4,
                            Some(json!({"content": message, "flags": 64})),
                        )).await;
                    }
                }
                _ => {
                    send_interaction_response(
                        http,
                        interaction_id,
                        interaction_token,
                        4,
                        Some(json!({"content": "Unknown subcommand", "flags": 64})),
                    )
                    .await;
                }
            }
        }

        "agent" => {
            // This preference is scoped to a guild.
            if guild_id.is_empty() {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(json!({"content": "❌ /agent 只能在伺服器中使用", "flags": 64})),
                )
                .await;
                return;
            }
            // Saving the preference still requires MANAGE_GUILD.
            if !has_manage_guild_permission(data) {
                send_interaction_response(
                    http,
                    interaction_id,
                    interaction_token,
                    4,
                    Some(
                        json!({"content": "❌ 需要「管理伺服器」權限才能設定 AI 員工偏好", "flags": 64}),
                    ),
                )
                .await;
                return;
            }

            let agent_name = cmd_data["options"]
                .as_array()
                .and_then(|opts| opts.first())
                .and_then(|o| o["value"].as_str())
                .unwrap_or("");

            let access = DiscordManagementAccess::new(ctx, app_id, guild_id, channel_id, invoker);
            if !access.current().await {
                return;
            }
            let msg = agent_selection::save_guild_preference(ctx, guild_id, agent_name).await;
            crate::channel_routes::check_transport(access, send_interaction_response(
                http, interaction_id, interaction_token, 4,
                Some(json!({"content": msg, "flags": 64})),
            )).await;
        }

        _ => {
            send_interaction_response(
                http,
                interaction_id,
                interaction_token,
                4,
                Some(json!({"content": "Unknown command", "flags": 64})),
            )
            .await;
        }
    }
}

// ── Discord REST helpers ────────────────────────────────────

/// Send an interaction response.
/// Type 4 = CHANNEL_MESSAGE_WITH_SOURCE, 5 = DEFERRED, 6 = DEFERRED_UPDATE
async fn send_interaction_response(
    http: &reqwest::Client,
    interaction_id: &str,
    interaction_token: &str,
    response_type: u8,
    data: Option<Value>,
) -> bool {
    let body = json!({
        "type": response_type,
        "data": data.unwrap_or(json!({}))
    });

    let url = format!("{DISCORD_API}/interactions/{interaction_id}/{interaction_token}/callback");
    #[cfg(test)]
    let url = crate::test_channel_provider::url(interaction_token, &url);
    match http.post(&url).json(&body).send_authorized().await {
        Ok(response) if response.status().is_success() => true,
        Ok(response) => {
            debug!(status = %response.status(), "Discord declined interaction response");
            false
        }
        Err(error) => {
            error!("Discord interaction response error: {error}");
            false
        }
    }
}

/// Edit the original interaction response (for deferred responses).
/// Uses application_id (snowflake), NOT bot token, per Discord API docs.
async fn edit_interaction_response(
    http: &reqwest::Client,
    app_id: &str,
    interaction_token: &str,
    data: &Value,
    _home: &Path,
) {
    let cleaned = data.clone();

    let url = format!("{DISCORD_API}/webhooks/{app_id}/{interaction_token}/messages/@original");
    #[cfg(test)]
    let url = routing_test_transport::url(_home, interaction_token, &url);
    match http.patch(&url).json(&cleaned).send_authorized().await {
        Ok(resp) if !resp.status().is_success() => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            error!(
                "Discord edit interaction failed ({status}): {}",
                truncate_bytes(&duduclaw_security::credential_detect::mask(&body), 200)
            );
        }
        Err(e) => error!("Discord edit interaction error: {e}"),
        _ => {}
    }
}

// ── Channel → guild id persistence (W2-7 deep-link coords) ──
//
// `channel_link.rs`'s Discord deep link (`discord.com/channels/<guild>/...`)
// needs the guild id, but the gateway only sees it transiently on inbound
// Gateway events (`MESSAGE_CREATE`'s `guild_id` field) — nothing durable
// remembered a channel's guild anywhere a later `/goal` task creation or
// decision-card push could read it back from. Every inbound guild message
// (not DMs — `guild_id` is empty there) upserts `channel_id -> guild_id`
// here; callers snapshot it onto their own record (`TaskRow.
// source_discord_guild_id`, `decision_message_store::CardEntry`) at write
// time rather than re-reading this cache live, so a link keeps resolving
// even after the bot leaves the guild or this cache is pruned/reset.

const CHANNEL_GUILD_STORE_FILE: &str = "discord_channel_guilds.json";
/// Hard cap on distinct channels remembered. No per-entry timestamp is
/// tracked (this is a small best-effort cache, not an audit log), so once
/// full, unseen channels are simply not recorded until the file is pruned by
/// an operator — degrading to "no link" for the newest channels only, never
/// panicking or growing the file unbounded.
const CHANNEL_GUILD_STORE_CAP: usize = 1_000;

fn channel_guild_store_path(home_dir: &Path) -> std::path::PathBuf {
    home_dir.join(CHANNEL_GUILD_STORE_FILE)
}

fn load_channel_guild_store(home_dir: &Path) -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(channel_guild_store_path(home_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Record `channel_id -> guild_id`. Best-effort and non-fatal: a write
/// failure only means a later deep link degrades to `None`, never blocks
/// message handling. No-ops for DMs (`guild_id` empty) and for a mapping
/// that's already up to date (skips a disk write on every single message in
/// a hot channel).
pub(crate) fn record_channel_guild(home_dir: &Path, channel_id: &str, guild_id: &str) {
    if channel_id.is_empty() || guild_id.is_empty() {
        return;
    }
    let path = channel_guild_store_path(home_dir);
    let channel_id = channel_id.to_string();
    let guild_id = guild_id.to_string();
    let result = duduclaw_core::with_file_lock(&path, || {
        let mut store = load_channel_guild_store(home_dir);
        if store.get(&channel_id).map(String::as_str) == Some(guild_id.as_str()) {
            return Ok(()); // already current — skip the write
        }
        if !store.contains_key(&channel_id) && store.len() >= CHANNEL_GUILD_STORE_CAP {
            return Ok(()); // full; degrade rather than grow unbounded
        }
        store.insert(channel_id.clone(), guild_id.clone());
        let bytes = serde_json::to_vec(&store).map_err(std::io::Error::other)?;
        // Atomic replace (temp + rename), matching decision_message_store's
        // pattern for the same class of small durable JSON state.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &path)
    });
    if let Err(e) = result {
        tracing::debug!(%channel_id, error = %e, "discord: failed to persist channel->guild mapping (non-fatal)");
    }
}

/// Look up a previously-recorded guild id for a Discord channel. `None` when
/// never seen (DM, or no message from that channel has reached this gateway
/// yet) — the caller (task/decision-card creation) must treat this as an
/// honest gap, not fabricate a value.
pub fn guild_id_for_channel(home_dir: &Path, channel_id: &str) -> Option<String> {
    if channel_id.is_empty() {
        return None;
    }
    load_channel_guild_store(home_dir).get(channel_id).cloned()
}

#[cfg(test)]
mod channel_guild_tests {
    use super::{CHANNEL_GUILD_STORE_CAP, guild_id_for_channel, record_channel_guild};

    #[test]
    fn round_trip_write_then_read() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(guild_id_for_channel(dir.path(), "chan-1"), None);
        record_channel_guild(dir.path(), "chan-1", "guild-1");
        assert_eq!(
            guild_id_for_channel(dir.path(), "chan-1"),
            Some("guild-1".to_string())
        );
    }

    #[test]
    fn dm_messages_are_never_recorded() {
        // MESSAGE_CREATE's guild_id is empty for DMs — must not pollute the
        // store with a channel->"" mapping.
        let dir = tempfile::tempdir().unwrap();
        record_channel_guild(dir.path(), "dm-chan", "");
        assert_eq!(guild_id_for_channel(dir.path(), "dm-chan"), None);
    }

    #[test]
    fn blank_channel_id_is_never_recorded() {
        let dir = tempfile::tempdir().unwrap();
        record_channel_guild(dir.path(), "", "guild-1");
        assert_eq!(guild_id_for_channel(dir.path(), ""), None);
    }

    #[test]
    fn lookup_unknown_channel_is_none_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(guild_id_for_channel(dir.path(), "never-seen"), None);
    }

    #[test]
    fn guild_can_change_for_the_same_channel_id() {
        // Exceedingly unlikely on real Discord (snowflakes don't get
        // reused across guilds) but the store must not get stuck on a
        // stale value if it ever did.
        let dir = tempfile::tempdir().unwrap();
        record_channel_guild(dir.path(), "chan-1", "guild-1");
        record_channel_guild(dir.path(), "chan-1", "guild-2");
        assert_eq!(
            guild_id_for_channel(dir.path(), "chan-1"),
            Some("guild-2".to_string())
        );
    }

    #[test]
    fn store_does_not_grow_past_cap() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..(CHANNEL_GUILD_STORE_CAP + 5) {
            record_channel_guild(dir.path(), &format!("chan-{i}"), "guild-x");
        }
        let store = super::load_channel_guild_store(dir.path());
        assert!(store.len() <= CHANNEL_GUILD_STORE_CAP);
        // The first CAP channels seen must still be present (fail-safe:
        // degrade for the newest unseen channels, not evict known-good data).
        assert_eq!(store.get("chan-0"), Some(&"guild-x".to_string()));
    }
}

// ── Config ──────────────────────────────────────────────────

async fn read_discord_token(home_dir: &Path) -> Option<String> {
    crate::config_crypto::read_encrypted_config_field(home_dir, "channels", "discord_bot_token")
        .await
}

#[cfg(test)]
mod backoff_tests {
    use super::token_check_backoff_secs;

    #[test]
    fn schedule_grows_exponentially_and_caps_at_15min() {
        // Lock down the published progression. If anyone touches the
        // formula, this test should force them to update the schedule
        // intentionally.
        assert_eq!(token_check_backoff_secs(1), 60);
        assert_eq!(token_check_backoff_secs(2), 120);
        assert_eq!(token_check_backoff_secs(3), 240);
        assert_eq!(token_check_backoff_secs(4), 480);
        assert_eq!(token_check_backoff_secs(5), 900); // capped
        assert_eq!(token_check_backoff_secs(6), 900); // still capped
    }

    #[test]
    fn streak_zero_does_not_underflow_or_return_zero() {
        // streak=0 shouldn't ever happen in the call site (we increment
        // before computing), but guard against the regression where
        // `n.saturating_sub(1)` of an underflow returned 0s sleeps.
        assert_eq!(token_check_backoff_secs(0), 60);
    }

    #[test]
    fn extreme_streak_is_clamped_not_overflowed() {
        // Catch the bug where `60u64 << streak` would overflow at streak=58.
        // checked_shl returning None should fall through to CAP.
        assert_eq!(token_check_backoff_secs(100), 900);
        assert_eq!(token_check_backoff_secs(u32::MAX), 900);
    }
}

#[cfg(test)]
mod invalid_session_tests {
    use super::invalid_session_jitter_ms;

    #[test]
    fn jitter_stays_within_discord_spec_1_to_5s() {
        // Discord spec is 1000-5000ms. Sample a few values across the
        // nanos space and prove they all fall in the band.
        for nanos in [0u32, 1, 999, 1000, 3999, 4000, 7777, u32::MAX] {
            let ms = invalid_session_jitter_ms(nanos);
            assert!(
                (1000..=5000).contains(&ms),
                "jitter for nanos={nanos} = {ms} ms, expected [1000, 5000]"
            );
        }
    }

    #[test]
    fn jitter_distributes_across_band_not_clipped_to_one_value() {
        // Sweep input, ensure the output set has more than one value.
        // Catches the "always 1000" regression that would silently break
        // jitter without breaking the bounds test above.
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for nanos in 0..50_000u32 {
            seen.insert(invalid_session_jitter_ms(nanos));
        }
        assert!(
            seen.len() > 100,
            "jitter looks clipped: only {} values",
            seen.len()
        );
    }
}

#[cfg(test)]
mod reply_context_tests {
    use super::*;

    #[test]
    fn referenced_message_builds_quote_block() {
        let data = serde_json::json!({
            "content": "這是你發的嗎",
            "referenced_message": {
                "author": { "id": "BOT1", "username": "trader" },
                "content": "已送出委託 2317 8 股 @264"
            }
        });
        let block = discord_reply_context(&data, "BOT1").expect("quote block");
        assert!(block.contains("2317"));
        assert!(block.contains(channel_format::QUOTED_SELF_LABEL));
    }

    #[test]
    fn non_reply_and_deleted_reference_yield_none() {
        let plain = serde_json::json!({ "content": "hello" });
        assert!(discord_reply_context(&plain, "BOT1").is_none());
        // Discord sends an explicit null when the referenced message was deleted.
        let deleted = serde_json::json!({ "content": "hi", "referenced_message": null });
        assert!(discord_reply_context(&deleted, "BOT1").is_none());
    }

    #[test]
    fn attachment_only_reference_gets_placeholder() {
        let data = serde_json::json!({
            "content": "這個檔案是什麼",
            "referenced_message": {
                "author": { "id": "U2", "username": "amy" },
                "content": "",
                "attachments": [ { "id": "1" } ]
            }
        });
        let block = discord_reply_context(&data, "BOT1").expect("quote block");
        assert!(block.contains("附件訊息"));
        assert!(block.contains("amy"));
    }
}

#[cfg(test)]
mod thread_archive_tests {
    use super::thread_archive_minutes;

    #[test]
    fn archive_minutes_accepts_only_discord_values() {
        assert_eq!(thread_archive_minutes("60"), 60);
        assert_eq!(thread_archive_minutes("4320"), 4320);
        assert_eq!(thread_archive_minutes(" 10080 "), 10080);
        assert_eq!(thread_archive_minutes("1440"), 1440);
        assert_eq!(thread_archive_minutes("30"), 1440);
        assert_eq!(thread_archive_minutes(""), 1440);
        assert_eq!(thread_archive_minutes("abc"), 1440);
    }
}

#[cfg(test)]
mod transient_receipt_tests {
    use super::*;
    use crate::decision_notify::native_loop_fixture::NativeCuFixture;
    use crate::test_channel_provider::TestChannelProvider;

    #[tokio::test]
    async fn discord_transient_receipt_requires_success_before_adopting_message_id() {
        let provider = TestChannelProvider::start().await;
        let http = reqwest::Client::new();
        let path = "/channels/9001/messages";
        let url =
            crate::test_channel_provider::url(&provider.token, &format!("{DISCORD_API}{path}"));
        for (status, id, expected) in [
            (429, "9002", None),
            (503, "9002", None),
            (200, "", None),
            (200, "9002", Some("9002")),
        ] {
            provider.enqueue_response(path, json!({"__status": status, "id": id}));
            let received =
                post_discord_transient(http.post(&url).json(&json!({"content": "progress"}))).await;
            assert_eq!(received.as_deref(), expected);
        }
        assert_eq!(provider.requests().len(), 4);
    }

    #[tokio::test]
    async fn discord_parent_guide_requires_route_at_post_and_delete_and_successful_id() {
        for mode in [
            "allowed",
            "missing_route",
            "failed_post",
            "revoked_after_post",
        ] {
            let provider = TestChannelProvider::start().await;
            let fixture = NativeCuFixture::new(&provider.token).await;
            fixture
                .bind_channel_routes("discord", "A1", "H1", &["discord:9001"])
                .await;
            let (token, _transport) =
                routing_test_transport::install(fixture.home.path(), &provider.token);
            let route =
                crate::channel_routes::admit(&fixture.ctx, "discord", "A1", "discord:9001", "H1")
                    .await
                    .unwrap();
            let access = Arc::new(RoutedInteraction {
                ctx: fixture.ctx.clone(),
                admission: route,
                access: StatusAccess::new("A1", "9001", "H1", "G1", None),
                session: "discord:9001".into(),
                shared: true,
            });
            let revoke_route = || {
                duduclaw_auth::UserDb::new(&fixture.home.path().join("users.db"))
                    .unwrap()
                    .unbind_channel_identity("discord", "H1")
                    .unwrap();
            };
            let path = "/api/v10/channels/9001/messages";
            let status = if mode == "failed_post" { 503 } else { 200 };
            provider.enqueue_response(path, json!({"__status": status, "id": "9002"}));
            let http = reqwest::Client::new();
            let guide = send_thread_guide(&http, &token, access, "9000");
            match mode {
                "missing_route" => {
                    revoke_route();
                    guide.await;
                }
                "revoked_after_post" => {
                    let (arrived, release) = provider.hold_response(path);
                    tokio::join!(guide, async {
                        tokio::time::timeout(std::time::Duration::from_secs(3), arrived)
                            .await
                            .unwrap()
                            .unwrap();
                        revoke_route();
                        release.send(()).unwrap();
                    });
                }
                _ => guide.await,
            }
            let requests = provider.requests();
            assert_eq!(
                requests.len(),
                match mode {
                    "allowed" => 2,
                    "missing_route" => 0,
                    _ => 1,
                },
                "{mode}"
            );
            if let Some(post) = requests.first() {
                assert_eq!(post.method, "POST");
                assert_eq!(post.path, path);
                assert_eq!(post.body["message_reference"]["channel_id"], "9001");
                assert_eq!(post.body["message_reference"]["message_id"], "9000");
                assert_eq!(post.authorization, Some(format!("Bot {token}")));
            }
            if mode == "allowed" {
                assert_eq!(requests[1].method, "DELETE");
                assert_eq!(requests[1].path, format!("{path}/9002"));
                assert_eq!(requests[1].authorization, Some(format!("Bot {token}")));
            }
        }
    }

    #[tokio::test]
    async fn discord_progress_cleans_up_when_turn_finishes_before_first_post_receipt() {
        for (status, expected_requests) in [(200, 2), (503, 1)] {
            let provider = TestChannelProvider::start().await;
            let fixture = NativeCuFixture::new(&provider.token).await;
            fixture
                .bind_channel_routes("discord", "A1", "H1", &["discord:9001"])
                .await;
            let (token, _transport) =
                routing_test_transport::install(fixture.home.path(), &provider.token);
            let route =
                crate::channel_routes::admit(&fixture.ctx, "discord", "A1", "discord:9001", "H1")
                    .await
                    .unwrap();
            let turn = crate::channel_routes::TurnStatus::new(
                fixture.ctx.clone(),
                Some(route.clone()),
                "discord:9001",
                "H1",
                Some(StatusAccess::new("A1", "9001", "H1", "G1", None)),
            )
            .await;
            let bound = route
                .open_turn_session(&fixture.ctx, "discord:9001")
                .await
                .unwrap();
            turn.scope(async {
                crate::channel_routes::bind_turn_status(
                    &route,
                    &route.session_id(),
                    &bound.created_at,
                );
            })
            .await;
            let tracker = Arc::new(DiscordProgressTracker::new(
                reqwest::Client::new(),
                token.clone(),
                "9001".into(),
                fixture.home.path().to_path_buf(),
                turn,
            ));
            let path = "/api/v10/channels/9001/messages";
            provider.enqueue_response(path, json!({"__status": status, "id": "9002"}));
            let (arrived, release) = provider.hold_response(path);

            let update_tracker = tracker.clone();
            let update_task = tokio::spawn(async move {
                update_tracker.update("working...".into()).await;
            });
            tokio::time::timeout(std::time::Duration::from_secs(3), arrived)
                .await
                .unwrap()
                .unwrap();

            // Revoke the route while the first POST is still in flight; cleanup
            // must still delete a late positive receipt under original authority.
            duduclaw_auth::UserDb::new(&fixture.home.path().join("users.db"))
                .unwrap()
                .unbind_channel_identity("discord", "H1")
                .unwrap();

            let finish_tracker = tracker.clone();
            let finish_task = tokio::spawn(async move {
                finish_tracker.finish().await;
            });
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while !tracker.finished.load(Ordering::Acquire) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            release.send(()).unwrap();
            update_task.await.unwrap();
            finish_task.await.unwrap();

            // Late updates after turn completion must not post any orphan message.
            tracker.update("too late".into()).await;

            let state = tracker.state.lock().await;
            assert!(state.finished);
            assert!(state.id.is_none());
            drop(state);

            let requests = provider.requests();
            assert_eq!(requests.len(), expected_requests, "status={status}");
            assert_eq!(requests[0].method, "POST");
            assert_eq!(requests[0].path, path);
            assert_eq!(requests[0].authorization, Some(format!("Bot {token}")));
            if status == 200 {
                assert_eq!(requests[1].method, "DELETE");
                assert_eq!(requests[1].path, format!("{path}/9002"));
                assert_eq!(requests[1].authorization, Some(format!("Bot {token}")));
            }
        }
    }
}

#[cfg(test)]
mod native_callback_acl_tests {
    use super::*;
    use crate::decision_notify::native_loop_fixture::*;
    use crate::test_channel_provider::TestChannelProvider;
    struct BlockDecisionSender(Arc<ReplyContext>);

    #[async_trait::async_trait]
    impl crate::channel_routes::LiveTransportCheck for BlockDecisionSender {
        async fn valid(&self) -> bool {
            self.0
                .channel_settings
                .set("discord", "global", "blocked_users", r#"["H1"]"#)
                .await
                .unwrap();
            true
        }
    }

    #[tokio::test]
    async fn discord_decision_callback_rechecks_original_access_at_send() {
        for revoke in [false, true] {
            let provider = TestChannelProvider::start().await;
            let fixture = NativeCuFixture::new(&provider.token).await;
            let context = crate::approval::DecisionContext {
                channel: "discord".into(),
                account_id: "A1".into(),
                conversation_id: "C1".into(),
                principal_id: "H1".into(),
            };
            let id = pending_native_request(&fixture, context).await;
            let data = json!({
                "guild_id": "G1", "channel_id": "C1",
                "channel": {"id":"C1", "type":11, "guild_id":"G1"},
                "member": {"user":{"id":"H1"}},
                "data": {"custom_id": crate::decision_action::encode(
                    crate::decision_action::DecisionSource::Approval,
                    crate::decision_action::DecisionAct::Approve,
                    id.as_str(),
                )},
            });
            fixture
                .ctx
                .channel_settings
                .set(
                    "discord",
                    "global",
                    "allowed_users",
                    r#"["discord:thread:C1","H1"]"#,
                )
                .await
                .unwrap();
            let http = reqwest::Client::new();
            let press = handle_component_interaction(
                &data,
                "decision-send",
                &provider.token,
                "A1",
                &http,
                &fixture.ctx,
                None,
            );
            if revoke {
                crate::channel_routes::check_transport(
                    Arc::new(BlockDecisionSender(fixture.ctx.clone())),
                    press,
                )
                .await;
                assert_eq!(
                    fixture
                        .ctx
                        .channel_settings
                        .get("discord", "global", "blocked_users")
                        .await
                        .as_deref(),
                    Some(r#"["H1"]"#)
                );
            } else {
                press.await;
            }
            assert_native_approved(&fixture, &id).await;
            let requests = provider.requests();
            let callbacks: Vec<_> = requests
                .iter()
                .filter(|r| r.path.ends_with("/callback"))
                .collect();
            assert_eq!(callbacks.len(), usize::from(!revoke));
            if let Some(callback) = callbacks.first() {
                assert_eq!(callback.body["type"], 4);
                assert_eq!(callback.body["data"]["flags"], 64);
                assert!(
                    callback.body["data"]["content"]
                        .as_str()
                        .unwrap()
                        .contains("同意")
                );
            }
        }
    }

    #[tokio::test]
    async fn actual_native_callback_rechecks_sql_revocation_and_fails_closed() {
        for mode in [
            "allow",
            "session_allow",
            "thread_allow",
            "missing_type",
            "user",
            "blocked",
            "channel",
            "guild",
            "pairing",
            "corrupt",
            "db",
            "binding",
        ] {
            let provider = TestChannelProvider::start().await;
            let fixture = NativeCuFixture::new(&provider.token).await;
            let context = crate::approval::DecisionContext {
                channel: "discord".into(),
                account_id: "A1".into(),
                principal_id: "H1".into(),
                conversation_id: "C1".into(),
            };
            let id = pending_native_request(&fixture, context).await;
            let allowed = matches!(mode, "allow" | "session_allow" | "thread_allow");
            if mode == "session_allow" || mode == "thread_allow" || mode == "missing_type" {
                fixture
                    .ctx
                    .channel_settings
                    .set(
                        "discord",
                        "global",
                        "allowed_users",
                        // F4: both the person and the conversation are listed.
                        if mode == "thread_allow" {
                            r#"["discord:thread:C1","H1"]"#
                        } else {
                            r#"["discord:C1","H1"]"#
                        },
                    )
                    .await
                    .unwrap();
            } else {
                revoke_native_access(&fixture, "discord", "G1", mode).await;
            }
            let mut data = json!({
                "guild_id": "G1",
                "channel_id": "C1",
                "channel": {"id":"C1","type":0,"guild_id":"G1"},
                "member": {"user":{"id":"H1"}},
                "data": {"custom_id": crate::decision_action::encode(
                    crate::decision_action::DecisionSource::Approval,
                    crate::decision_action::DecisionAct::Approve,
                    id.as_str()
                )}
            });
            if mode == "thread_allow" {
                data["channel"]["type"] = json!(11);
            }
            if mode == "missing_type" {
                data["channel"].as_object_mut().unwrap().remove("type");
            }
            if !allowed && mode != "missing_type" {
                provider
                    .enqueue_response("/channels/C1", json!({"id":"C1","type":0,"guild_id":"G1"}));
                handle_message_create(&json!({
                    "id": "text-revoke",
                    "author": {"id":"H1","username":"Human","bot":false},
                    "channel_id": "C1",
                    "guild_id": "G1",
                    "content": format!("確認 {}",id.as_str())
                }),"BOT",&reqwest::Client::new(),&provider.token,&fixture.ctx,None,"A1").await;
                assert_native_pending(&fixture, &id).await;
            }
            handle_component_interaction(
                &data,
                "native-test",
                &provider.token,
                "A1",
                &reqwest::Client::new(),
                &fixture.ctx,
                None,
            )
            .await;
            if allowed {
                assert_native_approved(&fixture, &id).await;
            } else {
                assert_native_pending(&fixture, &id).await;
            }
            assert!(
                provider
                    .requests()
                    .iter()
                    .any(|r| r.path.ends_with("/callback")
                        && r.body["data"]["content"].as_str().is_some_and(|text| {
                            if allowed {
                                text.contains("同意")
                            } else {
                                text.contains("⚠")
                            }
                        })),
                "native rejection did not ACK {mode}"
            );
        }
    }
}

#[cfg(test)]
mod thread_type_decision_acl_tests {
    use super::*;
    use crate::decision_notify::native_loop_fixture::*;

    #[tokio::test]
    async fn official_thread_types_use_same_session_in_native_and_text_decisions() {
        for channel_type in [10, 11, 12] {
            for mode in ["allow", "blocked", "base_only"] {
                for native in [false, true] {
                    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
                    let fixture = NativeCuFixture::new(&provider.token).await;
                    let context = crate::approval::DecisionContext {
                        channel: "discord".into(),
                        account_id: "A1".into(),
                        conversation_id: "C1".into(),
                        principal_id: "H1".into(),
                    };
                    let id = pending_native_request(&fixture, context).await;
                    fixture
                        .ctx
                        .channel_settings
                        .set(
                            "discord",
                            "global",
                            "allowed_users",
                            // F4: both the person and the conversation are listed.
                            if mode == "base_only" {
                                r#"["discord:C1","H1"]"#
                            } else {
                                r#"["discord:thread:C1","H1"]"#
                            },
                        )
                        .await
                        .unwrap();
                    fixture
                        .ctx
                        .channel_settings
                        .set(
                            "discord",
                            "global",
                            "blocked_users",
                            if mode == "blocked" {
                                r#"["discord:thread:C1"]"#
                            } else {
                                "[]"
                            },
                        )
                        .await
                        .unwrap();
                    if native {
                        let data = json!({
                            "guild_id": "G1",
                            "channel_id": "C1",
                            "channel": {"id":"C1","type":channel_type,"guild_id":"G1"},
                            "member": {"user":{"id":"H1"}},
                            "data": {"custom_id": crate::decision_action::encode(
                                crate::decision_action::DecisionSource::Approval,
                                crate::decision_action::DecisionAct::Approve,
                                id.as_str()
                            )}
                        });
                        handle_component_interaction(
                            &data,
                            "thread-types",
                            &provider.token,
                            "A1",
                            &reqwest::Client::new(),
                            &fixture.ctx,
                            None,
                        )
                        .await;
                    } else {
                        provider.enqueue_response(
                            "/channels/C1",
                            json!({"id":"C1","type":channel_type,"guild_id":"G1"}),
                        );
                        let data = json!({
                            "id": "thread-types",
                            "channel_id": "C1",
                            "guild_id": "G1",
                            "author": {"id":"H1","bot":false},
                            "content": format!("approve {}",id.as_str())
                        });
                        handle_message_create(
                            &data,
                            "BOT",
                            &reqwest::Client::new(),
                            &provider.token,
                            &fixture.ctx,
                            None,
                            "A1",
                        )
                        .await;
                    }
                    if mode == "allow" {
                        assert_native_approved(&fixture, &id).await;
                    } else {
                        assert_native_pending(&fixture, &id).await;
                    }
                }
            }
        }
    }

    #[test]
    fn official_partial_channel_thread_types_and_unknown_types_refuse_classification() {
        for channel_type in [10, 11, 12] {
            assert_eq!(discord_thread_kind(channel_type), Some(true));
            assert_eq!(
                discord_component_session(
                    &json!({"channel_id":"C1","channel":{"id":"C1","type":channel_type}})
                ),
                "discord:thread:C1"
            );
        }
        assert_eq!(discord_thread_kind(999), None);
        assert_eq!(
            discord_component_session(&json!({"channel_id":"C1","channel":{"id":"C1","type":999}})),
            ""
        );
    }
}

#[cfg(test)]
mod current_channel_lookup_acl_tests {
    use super::*;
    use crate::decision_notify::native_loop_fixture::*;

    #[tokio::test]
    async fn message_create_resolves_current_channel_not_child_thread_or_absent_type() {
        for mode in [
            "parent_blocked",
            "type10_allow",
            "type11_allow",
            "type12_allow",
            "type10_base",
            "type11_base",
            "type12_base",
            "error",
            "id_mismatch",
            "guild_mismatch",
            "unknown",
        ] {
            for transformed in [false, true] {
                let provider = crate::test_channel_provider::TestChannelProvider::start().await;
                let fixture = NativeCuFixture::new(&provider.token).await;
                let context = crate::approval::DecisionContext {
                    channel: "discord".into(),
                    account_id: "A1".into(),
                    conversation_id: "C1".into(),
                    principal_id: "H1".into(),
                };
                let id = pending_native_request(&fixture, context).await;
                let kind = if mode.contains("11") {
                    11
                } else if mode.contains("12") {
                    12
                } else if mode == "parent_blocked" {
                    0
                } else {
                    10
                };
                let allow = mode.ends_with("_allow");
                fixture
                    .ctx
                    .channel_settings
                    .set(
                        "discord",
                        "global",
                        "allowed_users",
                        // F4: both the person and the conversation are listed.
                        if allow {
                            r#"["discord:thread:C1","H1"]"#
                        } else if mode.ends_with("_base") {
                            r#"["discord:C1","H1"]"#
                        } else {
                            r#"["H1"]"#
                        },
                    )
                    .await
                    .unwrap();
                fixture
                    .ctx
                    .channel_settings
                    .set(
                        "discord",
                        "global",
                        "blocked_users",
                        if mode == "parent_blocked" {
                            r#"["discord:C1"]"#
                        } else {
                            "[]"
                        },
                    )
                    .await
                    .unwrap();
                let mut channel = json!({"id":"C1","type":kind,"guild_id":"G1"});
                if mode == "id_mismatch" {
                    channel["id"] = json!("OTHER");
                }
                if mode == "guild_mismatch" {
                    channel["guild_id"] = json!("OTHER");
                }
                if mode == "unknown" {
                    channel["type"] = json!(999);
                }
                provider.enqueue_response("/channels/C1", channel);
                if mode == "error" {
                    provider.refuse();
                }
                let message = json!({
                    "id": "current-channel",
                    "channel_id": "C1",
                    "guild_id": "G1",
                    "thread": {"id":"CHILD"},
                    "position": 4,
                    "author": {"id":"H1","bot":false},
                    "mentions": [{"id":"BOT"}],
                    "content": format!("{}approve {}",if transformed { "<@BOT> " } else { "" },id.as_str())
                });
                handle_message_create(
                    &message,
                    "BOT",
                    &reqwest::Client::new(),
                    &provider.token,
                    &fixture.ctx,
                    None,
                    "A1",
                )
                .await;
                if allow {
                    assert_native_approved(&fixture, &id).await;
                } else {
                    assert_native_pending(&fixture, &id).await;
                }
                let lookups: Vec<_> = provider
                    .requests()
                    .into_iter()
                    .filter(|r| r.path.ends_with("/channels/C1"))
                    .collect();
                assert_eq!(lookups.len(), 1, "{mode}, transformed={transformed}");
                assert_eq!(
                    lookups[0].authorization.as_deref(),
                    Some(format!("Bot {}", provider.token).as_str())
                );
            }
        }
    }
}

#[cfg(test)]
mod ordinary_dispatch_probe {
    use std::sync::{Arc, Mutex, OnceLock};
    type Records = Arc<Mutex<Vec<String>>>;
    fn probes() -> &'static Mutex<std::collections::HashMap<String, Records>> {
        static PROBES: OnceLock<Mutex<std::collections::HashMap<String, Records>>> =
            OnceLock::new();
        PROBES.get_or_init(Default::default)
    }
    pub(super) fn install(token: &str) -> Records {
        let records = Arc::new(Mutex::new(Vec::new()));
        probes()
            .lock()
            .unwrap()
            .insert(token.into(), records.clone());
        records
    }
    pub(super) fn record_if_installed(token: &str, session: &str) -> bool {
        let Some(records) = probes().lock().unwrap().remove(token) else {
            return false;
        };
        records.lock().unwrap().push(session.into());
        true
    }
    pub(super) fn remove(token: &str) {
        probes().lock().unwrap().remove(token);
    }
}

#[cfg(test)]
mod ordinary_current_channel_acl_tests {
    use super::*;
    use crate::decision_notify::native_loop_fixture::NativeCuFixture;
    async fn bind_routes(fixture: &NativeCuFixture, conversations: &[&str]) {
        use duduclaw_auth::{AccessLevel, UserDb, UserRole};

        let home = fixture.home.path();
        crate::trigger_route::tests::write_agent(
            &home.join("agents"),
            "alice",
            "Alice",
            "",
            "specialist",
            "\n[runtime]\nprovider='claude'\n",
        );
        fixture.ctx.registry.write().await.scan().await.unwrap();
        let users = UserDb::new(&home.join("users.db")).unwrap();
        let caller = users.create_user(
            "discord-admin@example.test",
            "Discord administrator",
            "Synthetic-Route-23456",
            UserRole::Admin,
        ).unwrap();
        users.bind_agent(&caller.id, "alice", AccessLevel::Operator).unwrap();
        users.bind_channel_identity(&caller.id, "discord", "H1", true).unwrap();
        let bindings: Vec<_> = conversations.iter().map(|&session| {
            ("discord", "A1", session, "H1", caller.id.as_str(), "alice")
        }).collect();
        let (plan, digest) = crate::channel_routes::fixture_plan(home, "discord-current-fixture", &bindings);
        crate::channel_routes::apply(home, &plan, &digest).unwrap();
    }

    async fn seed(fixture: &NativeCuFixture, conversations: &[&str]) -> [String; 2] {
        bind_routes(fixture, conversations).await;
        let mut ids = ["discord:9001".to_owned(), "discord:thread:9001".to_owned()];
        for (id, text) in ids.iter_mut().zip([
            "base-history",
            "thread-history",
        ]) {
            if conversations.contains(&id.as_str()) {
                let route = crate::channel_routes::admit(&fixture.ctx, "discord", "A1", id, "H1")
                    .await.unwrap();
                let session = route.open_turn_session(&fixture.ctx, id).await.unwrap();
                assert_ne!(session.id, *id);
                *id = session.id;
            } else {
                fixture.ctx.session_manager.get_or_create(id, "alice").await.unwrap();
            }
            fixture
                .ctx
                .session_manager
                .append_message(id, "user", text, 1)
                .await
                .unwrap();
        }
        ids
    }
    /// RM-173: `/new` moves the conversation to `{id}#cleared:{ms}` (archived,
    /// reason `user`) and leaves no row at `id`. Asserts exactly one of the
    /// two states and reports whether the conversation was cleared.
    fn archived(fixture: &NativeCuFixture, session: &str) -> bool {
        match cleared_id(fixture, session) {
            Some(_) => {
                let db =
                    rusqlite::Connection::open(fixture.home.path().join("sessions.db")).unwrap();
                let live: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
                        [session],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(!live, "a cleared id has no row until the next message");
                true
            }
            None => {
                let db =
                    rusqlite::Connection::open(fixture.home.path().join("sessions.db")).unwrap();
                db.query_row(
                    "SELECT archived_at IS NOT NULL FROM sessions WHERE id=?1",
                    [session],
                    |row| row.get(0),
                )
                .unwrap()
            }
        }
    }
    fn cleared_id(fixture: &NativeCuFixture, session: &str) -> Option<String> {
        let db = rusqlite::Connection::open(fixture.home.path().join("sessions.db")).unwrap();
        rusqlite::OptionalExtension::optional(db.query_row(
            "SELECT id FROM sessions WHERE substr(id,1,length(?1)+9)=?1||'#cleared:'
               AND archived_at IS NOT NULL AND archive_reason='user'",
            [session],
            |row| row.get(0),
        ))
        .unwrap()
    }
    fn message(content: &str) -> Value {
        json!({
            "id": "7001",
            "channel_id": "9001",
            "guild_id": "G1",
            "thread": {"id":"CHILD"},
            "position": 4,
            "author": {"id":"H1","bot":false},
            "content": content
        })
    }
    async fn invoke(
        fixture: &NativeCuFixture,
        provider: &crate::test_channel_provider::TestChannelProvider,
        content: &str,
    ) {
        handle_message_create(
            &message(content),
            "BOT",
            &reqwest::Client::new(),
            &provider.token,
            &fixture.ctx,
            None,
            "A1",
        )
        .await;
    }
    #[tokio::test]
    async fn ordinary_and_new_use_authoritative_thread_subject_with_auto_thread_on_or_off() {
        for kind in [10, 11, 12] {
            for auto_thread in [false, true] {
                for mode in ["thread_allow", "thread_blocked", "base_only"] {
                    for content in ["ordinary conversation", "/new"] {
                        let provider =
                            crate::test_channel_provider::TestChannelProvider::start().await;
                        let fixture = NativeCuFixture::new(&provider.token).await;
                        let bound_session = if mode == "base_only" { "discord:9001" } else { "discord:thread:9001" };
                        let [base_session, thread_session] = seed(&fixture, &[bound_session]).await;
                        let records = ordinary_dispatch_probe::install(&provider.token);
                        fixture
                            .ctx
                            .channel_settings
                            .set(
                                "discord",
                                "G1",
                                "auto_thread",
                                if auto_thread { "true" } else { "false" },
                            )
                            .await
                            .unwrap();
                        fixture
                            .ctx
                            .channel_settings
                            .set(
                                "discord",
                                "global",
                                "allowed_users",
                                // F4: both the person and the conversation are listed.
                                match mode {
                                    "thread_allow" => r#"["discord:thread:9001","H1"]"#,
                                    "thread_blocked" => r#"["H1"]"#,
                                    _ => r#"["discord:9001","H1"]"#,
                                },
                            )
                            .await
                            .unwrap();
                        fixture
                            .ctx
                            .channel_settings
                            .set(
                                "discord",
                                "global",
                                "blocked_users",
                                if mode == "thread_blocked" {
                                    r#"["discord:thread:9001"]"#
                                } else {
                                    "[]"
                                },
                            )
                            .await
                            .unwrap();
                        provider.enqueue_response(
                            "/channels/9001",
                            json!({"id":"9001","guild_id":"G1","type":kind}),
                        );
                        invoke(&fixture, &provider, content).await;
                        let allowed = mode == "thread_allow";
                        assert_eq!(
                            *records.lock().unwrap(),
                            if allowed && content != "/new" {
                                vec!["discord:thread:9001".to_owned()]
                            } else {
                                vec![]
                            },
                            "kind={kind} auto={auto_thread} mode={mode} content={content}"
                        );
                        let base = fixture
                            .ctx
                            .session_manager
                            .get_messages(&base_session)
                            .await
                            .unwrap();
                        // RM-173: a cleared thread's history moves with it
                        // (kept, restorable) and the thread id starts fresh.
                        let thread_id = cleared_id(&fixture, &thread_session)
                            .unwrap_or_else(|| thread_session.clone());
                        let thread = fixture
                            .ctx
                            .session_manager
                            .get_messages(&thread_id)
                            .await
                            .unwrap();
                        assert_eq!(base.len(), 1);
                        assert_eq!(base[0].content, "base-history");
                        assert_eq!(thread.len(), 1, "archiving retains replayable history");
                        assert_eq!(thread[0].content, "thread-history");
                        if allowed && content == "/new" {
                            assert!(fixture
                                .ctx
                                .session_manager
                                .get_messages(&thread_session)
                                .await
                                .unwrap()
                                .is_empty());
                        }
                        assert!(!archived(&fixture, &base_session));
                        assert_eq!(
                            archived(&fixture, &thread_session),
                            allowed && content == "/new"
                        );
                        let requests = provider.requests();
                        if allowed && content == "/new" {
                            let mut replies = requests.iter().filter(|request| request.method == "POST");
                            let reply = replies.next().expect("clear acknowledges its original thread");
                            assert!(reply.path.ends_with("/channels/9001/messages"));
                            assert!(reply.body["content"].as_str().unwrap().contains("Session cleared"));
                            assert!(replies.next().is_none());
                        }
                        assert_eq!(
                            requests
                                .iter()
                                .filter(|r| r.path.ends_with("/channels/9001"))
                                .count(),
                            1
                        );
                        assert!(!requests.iter().any(|r| r.path.ends_with("/threads")));
                        assert_eq!(fixture.executed.load(Ordering::SeqCst), 0);
                        ordinary_dispatch_probe::remove(&provider.token);
                    }
                }
            }
        }
    }
    #[tokio::test]
    async fn failed_current_channel_lookup_cannot_dispatch_reset_history_or_create_thread() {
        for mode in ["error", "id", "guild", "unknown"] {
            for content in ["ordinary conversation", "/new"] {
                let provider = crate::test_channel_provider::TestChannelProvider::start().await;
                let fixture = NativeCuFixture::new(&provider.token).await;
                let [base_session, thread_session] =
                    seed(&fixture, &["discord:9001", "discord:thread:9001"]).await;
                let records = ordinary_dispatch_probe::install(&provider.token);
                fixture
                    .ctx
                    .channel_settings
                    .set("discord", "G1", "auto_thread", "true")
                    .await
                    .unwrap();
                let mut channel = json!({"id":"9001","guild_id":"G1","type":10});
                match mode {
                    "error" => provider.refuse(),
                    "id" => channel["id"] = json!("OTHER"),
                    "guild" => channel["guild_id"] = json!("OTHER"),
                    _ => channel["type"] = json!(999),
                }
                provider.enqueue_response("/channels/9001", channel);
                invoke(&fixture, &provider, content).await;
                assert!(records.lock().unwrap().is_empty());
                for (session, expected) in [
                    (&base_session, "base-history"),
                    (&thread_session, "thread-history"),
                ] {
                    let history = fixture.ctx.session_manager.get_messages(session).await.unwrap();
                    assert_eq!(
                        history.len(),
                        1
                    );
                    assert_eq!(history[0].content, expected);
                }
                assert!(!archived(&fixture, &base_session));
                assert!(!archived(&fixture, &thread_session));
                assert_eq!(
                    provider.requests().len(),
                    1,
                    "lookup failure sent other requests"
                );
                assert_eq!(fixture.executed.load(Ordering::SeqCst), 0);
                ordinary_dispatch_probe::remove(&provider.token);
            }
        }
    }
    #[tokio::test]
    async fn message_create_new_refuses_foreign_app_and_active_takeover() {
        for takeover in [false, true] {
            let provider = crate::test_channel_provider::TestChannelProvider::start().await;
            let fixture = NativeCuFixture::new(&provider.token).await;
            let native = "discord:thread:9001";
            let [base, thread] = seed(&fixture, &[native]).await;
            fixture.ctx.channel_settings.set(
                "discord", "global", "allowed_users", r#"["discord:thread:9001","H1"]"#,
            ).await.unwrap();
            if takeover {
                let path = fixture.home.path().join("config.toml");
                let raw = std::fs::read_to_string(&path).unwrap();
                std::fs::write(path, format!("{raw}\n[takeover]\nenabled=true\nduration_minutes=10\n")).unwrap();
                let route = crate::channel_routes::admit(&fixture.ctx, "discord", "A1", native, "H1")
                    .await.unwrap();
                crate::session::routed_takeover::with_event(
                    Some("synthetic-control".to_owned()),
                    crate::session::routed_takeover::intercept(&fixture.ctx, &route, "human handling"),
                ).await.unwrap().unwrap();
                assert!(!crate::session::routed_takeover::allows_ordinary(fixture.home.path(), &route).await);
            }
            let history = fixture.ctx.session_manager.get_messages(&thread).await.unwrap()
                .into_iter().map(|row| row.content).collect::<Vec<_>>();
            provider.enqueue_response("/channels/9001", json!({"id":"9001","guild_id":"G1","type":11}));
            handle_message_create(
                &message("/new"), "BOT", &reqwest::Client::new(), &provider.token,
                &fixture.ctx, None, if takeover { "A1" } else { "OTHER-APP" },
            ).await;
            assert!(!archived(&fixture, &base));
            assert!(!archived(&fixture, &thread));
            assert_eq!(fixture.ctx.session_manager.get_messages(&base).await.unwrap()[0].content, "base-history");
            assert_eq!(fixture.ctx.session_manager.get_messages(&thread).await.unwrap()
                .into_iter().map(|row| row.content).collect::<Vec<_>>(), history);
            let requests = provider.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].method, "GET");
            assert!(requests[0].path.ends_with("/channels/9001"));
            assert_eq!(fixture.executed.load(Ordering::SeqCst), 0);
        }
    }
    #[tokio::test]
    async fn authoritative_base_channel_can_create_thread_and_dispatch_new_identity() {
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let fixture = NativeCuFixture::new(&provider.token).await;
        let [base_session, _] = seed(&fixture, &["discord:9001"]).await;
        let records = ordinary_dispatch_probe::install(&provider.token);
        fixture
            .ctx
            .channel_settings
            .set("discord", "G1", "auto_thread", "true")
            .await
            .unwrap();
        fixture
            .ctx
            .channel_settings
            // F4: both the person and the conversation are listed.
            .set("discord", "global", "allowed_users", r#"["H1","discord:9001"]"#)
            .await
            .unwrap();
        provider.enqueue_response("/channels/9001", json!({"id":"9001","guild_id":"G1","type":0}));
        provider.enqueue_response("/channels/7001", json!({"__status":404}));
        provider.enqueue_response("/threads", json!({"id":"7001"}));
        provider.enqueue_response(
            "/channels/7001",
            json!({"id":"7001","guild_id":"G1","type":11,"parent_id":"9001"}),
        );
        invoke(&fixture, &provider, "ordinary conversation").await;
        assert_eq!(*records.lock().unwrap(), vec!["discord:thread:7001"]);
        assert_eq!(
            provider
                .requests()
                .iter()
                .filter(|r| r.path.ends_with("/threads"))
                .count(),
            1
        );
        let base = fixture.ctx.session_manager.get_messages(&base_session).await.unwrap();
        assert_eq!(base.len(), 1);
        assert_eq!(base[0].content, "base-history");
    }
    #[tokio::test]
    async fn authoritative_base_subject_with_auto_thread_off_preserves_thread_history() {
        for mode in ["base_allow", "base_blocked", "thread_only"] {
            for content in ["ordinary conversation", "/new"] {
                let provider = crate::test_channel_provider::TestChannelProvider::start().await;
                let fixture = NativeCuFixture::new(&provider.token).await;
                let bound_session = if mode == "thread_only" { "discord:thread:9001" } else { "discord:9001" };
                let [base_session, thread_session] = seed(&fixture, &[bound_session]).await;
                let records = ordinary_dispatch_probe::install(&provider.token);
                fixture
                    .ctx
                    .channel_settings
                    .set("discord", "G1", "auto_thread", "false")
                    .await
                    .unwrap();
                fixture
                    .ctx
                    .channel_settings
                    .set(
                        "discord",
                        "global",
                        "allowed_users",
                        // F4: both the person and the conversation are listed.
                        match mode {
                            "base_allow" => r#"["discord:9001","H1"]"#,
                            "base_blocked" => r#"["H1"]"#,
                            _ => r#"["discord:thread:9001","H1"]"#,
                        },
                    )
                    .await
                    .unwrap();
                fixture
                    .ctx
                    .channel_settings
                    .set(
                        "discord",
                        "global",
                        "blocked_users",
                        if mode == "base_blocked" {
                            r#"["discord:9001"]"#
                        } else {
                            "[]"
                        },
                    )
                    .await
                    .unwrap();
                provider
                    .enqueue_response("/channels/9001", json!({"id":"9001","guild_id":"G1","type":0}));
                invoke(&fixture, &provider, content).await;
                assert_eq!(
                    *records.lock().unwrap(),
                    if mode == "base_allow" && content != "/new" {
                        vec!["discord:9001".to_owned()]
                    } else {
                        vec![]
                    }
                );
                assert_eq!(
                    archived(&fixture, &base_session),
                    mode == "base_allow" && content == "/new"
                );
                if mode == "base_allow" && content == "/new" {
                    let requests = provider.requests();
                    let mut replies = requests.iter().filter(|request| request.method == "POST");
                    let reply = replies.next().expect("clear acknowledges its original channel");
                    assert!(reply.path.ends_with("/channels/9001/messages"));
                    assert!(reply.body["content"].as_str().unwrap().contains("Session cleared"));
                    assert!(replies.next().is_none());
                }
                assert!(!archived(&fixture, &thread_session));
                assert_eq!(
                    fixture
                        .ctx
                        .session_manager
                        .get_messages(&thread_session)
                        .await
                        .unwrap()[0]
                        .content,
                    "thread-history"
                );
                assert!(
                    !provider
                        .requests()
                        .iter()
                        .any(|r| r.path.ends_with("/threads"))
                );
                ordinary_dispatch_probe::remove(&provider.token);
            }
        }
    }

    #[tokio::test]
    async fn trusted_dm_absence_uses_base_session_without_guild_lookup() {
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let fixture = NativeCuFixture::new(&provider.token).await;
        bind_routes(&fixture, &["discord:9001"]).await;
        let records = ordinary_dispatch_probe::install(&provider.token);
        let mut data = message("ordinary conversation");
        data.as_object_mut().unwrap().remove("guild_id");
        handle_message_create(
            &data,
            "BOT",
            &reqwest::Client::new(),
            &provider.token,
            &fixture.ctx,
            None,
            "A1",
        )
        .await;
        assert_eq!(*records.lock().unwrap(), vec!["discord:9001"]);
        assert!(provider.requests().is_empty());
    }
}

#[cfg(test)]
mod normal_pairing_acl_tests {
    use super::*;
    use crate::decision_notify::native_loop_fixture::*;
    #[tokio::test]
    async fn actual_message_create_preserves_pairing_verdicts_and_strict_bound_isolation() {
        for scope in ["dm", "guild_base", "guild_thread"] {
            for mode in [
                "human",
                "session",
                "invalid",
                "expired",
                "human_blocked",
                "session_blocked",
                "db",
                "corrupt",
                "hint",
                "new_hint",
                "mention",
                "mention_ignored",
                "channel_blocked",
                "guild_blocked",
                "lookup",
            ] {
                if scope == "dm"
                    && matches!(
                        mode,
                        "mention_ignored" | "channel_blocked" | "guild_blocked" | "lookup"
                    )
                {
                    continue;
                }
                let provider = crate::test_channel_provider::TestChannelProvider::start().await;
                let fixture = NativeCuFixture::new(&provider.token).await;
                // The direct-refusal rate limit is process-wide, so each
                // synthetic conversation gets its own provider id.
                let channel_id = (uuid::Uuid::new_v4().as_u128() as u64).to_string();
                let session_id = if scope == "guild_thread" {
                    format!("discord:thread:{channel_id}")
                } else {
                    format!("discord:{channel_id}")
                };
                let session = session_id.as_str();
                let channel_path = format!("/channels/{channel_id}");
                fixture
                    .ctx
                    .session_manager
                    .get_or_create(session, "alice")
                    .await
                    .unwrap();
                fixture
                    .ctx
                    .session_manager
                    .append_message(session, "user", "history", 1)
                    .await
                    .unwrap();
                let records = ordinary_dispatch_probe::install(&provider.token);
                fixture
                    .ctx
                    .channel_settings
                    .set("discord", "global", "require_pairing", "true")
                    .await
                    .unwrap();
                fixture
                    .ctx
                    .channel_settings
                    .set("discord", "G1", "auto_thread", "false")
                    .await
                    .unwrap();
                let subject = if mode == "session" || mode == "session_blocked" {
                    session
                } else {
                    "H1"
                };
                let code = fixture
                    .ctx
                    .access_control
                    .generate_pairing_code(subject)
                    .await
                    .unwrap();
                if mode == "expired" {
                    let path = fixture.home.path().join("access_control.json");
                    let mut state: Value =
                        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    state["pending"][subject]["expires_at"] = json!("2000-01-01T00:00:00Z");
                    std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
                }
                if mode == "human_blocked" || mode == "session_blocked" {
                    fixture
                        .ctx
                        .channel_settings
                        .set(
                            "discord",
                            "global",
                            "blocked_users",
                            &serde_json::to_string(&[subject]).unwrap(),
                        )
                        .await
                        .unwrap();
                }
                if mode == "channel_blocked" {
                    fixture
                        .ctx
                        .channel_settings
                        .set("discord", "G1", "allowed_channels", r#"["OTHER"]"#)
                        .await
                        .unwrap();
                }
                if mode == "guild_blocked" {
                    fixture
                        .ctx
                        .channel_settings
                        .set("discord", "global", "allowed_guilds", r#"["OTHER"]"#)
                        .await
                        .unwrap();
                }
                if mode == "corrupt" {
                    fixture
                        .ctx
                        .channel_settings
                        .set("discord", "global", "require_pairing", "invalid")
                        .await
                        .unwrap();
                }
                if mode == "db" {
                    rusqlite::Connection::open(fixture.home.path().join("sessions.db"))
                        .unwrap()
                        .execute("DROP TABLE channel_settings", [])
                        .unwrap();
                }
                if mode == "mention_ignored" {
                    fixture
                        .ctx
                        .channel_settings
                        .set("discord", "G1", "mention_only", "true")
                        .await
                        .unwrap();
                }
                let context = crate::approval::DecisionContext {
                    channel: "discord".into(),
                    account_id: "A1".into(),
                    conversation_id: channel_id.clone(),
                    principal_id: "H1".into(),
                };
                // Mint under the same employee policy that the later route
                // fixture installs. Pairing itself still grants no route.
                if matches!(mode, "human" | "session") {
                    fixture.prepare_channel_agent().await;
                }
                let issued_policy = crate::approval::policy_revision(fixture.home.path(), "alice").unwrap();
                let id = pending_native_request(&fixture, context).await;
                let content = match mode {
                    "invalid" => "/pair invalid".into(),
                    "hint" => "ordinary conversation".into(),
                    "new_hint" => "/new".into(),
                    "mention" => format!("<@BOT> /pair {code}"),
                    _ => format!("/pair {code}"),
                };
                let mut data = json!({
                    "id": "pairing",
                    "channel_id": channel_id,
                    "author": {"id":"H1","bot":false},
                    "content": content
                });
                if scope != "dm" {
                    data["guild_id"] = json!("G1");
                    provider.enqueue_response(&channel_path,json!({
                        "id": channel_id,
                        "guild_id": "G1",
                        "type": if scope=="guild_thread" {10} else {0}
                    }));
                }
                if mode == "mention" {
                    data["mentions"] = json!([{"id":"BOT"}]);
                }
                if mode == "lookup" {
                    provider.refuse();
                }
                handle_message_create(
                    &data,
                    "BOT",
                    &reqwest::Client::new(),
                    &provider.token,
                    &fixture.ctx,
                    None,
                    "A1",
                )
                .await;
                let approved = fixture.ctx.access_control.runtime_approved_users().await;
                let success = matches!(mode, "human" | "session" | "mention");
                assert_eq!(
                    approved.iter().any(|id| id == subject),
                    success,
                    "scope={scope} mode={mode}"
                );
                assert!(
                    records.lock().unwrap().is_empty(),
                    "pairing must not dispatch a model"
                );
                assert_native_pending(&fixture, &id).await;
                let requests = provider.requests();
                let replies: Vec<_> = requests
                    .iter()
                    .filter_map(|r| r.body["content"].as_str())
                    .collect();
                if success {
                    assert!(replies.iter().any(|text| text.contains("配對成功")));
                } else if matches!(mode, "invalid" | "expired") {
                    assert!(
                        replies
                            .iter()
                            .any(|text| text.contains("配對碼錯誤或已過期"))
                    );
                } else if matches!(mode, "hint" | "new_hint") {
                    assert!(replies.iter().any(|text| text.contains("尚未配對")));
                } else {
                    assert!(
                        replies.is_empty(),
                        "blocked/unknown authority must not respond"
                    );
                }
                assert_eq!(
                    fixture
                        .ctx
                        .session_manager
                        .get_messages(session)
                        .await
                        .unwrap()
                        .len(),
                    1
                );
                let db =
                    rusqlite::Connection::open(fixture.home.path().join("sessions.db")).unwrap();
                let archived: bool = db
                    .query_row(
                        "SELECT archived_at IS NOT NULL FROM sessions WHERE id=?1",
                        [session],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(!archived, "unpaired /new must not archive history");
                assert!(!requests.iter().any(|r| r.path.ends_with("/threads")));
                if matches!(mode, "human" | "session") {
                    // Pairing opens channel access without authorizing an
                    // employee, and the native decision has its own scope.
                    let reopened = crate::access_control::AccessController::with_persistence(
                        fixture.home.path().join("access_control.json"),
                    );
                    assert!(
                        reopened.runtime_approved_users().await.iter().any(|id| id == subject)
                    );
                    let enqueue_metadata = || {
                        if scope != "dm" {
                            provider.enqueue_response(&channel_path, json!({
                                "id": channel_id, "guild_id": "G1",
                                "type": if scope == "guild_thread" {10} else {0}
                            }));
                        }
                    };
                    let home = fixture.home.path();
                    let first_request = provider.requests().len();
                    data["id"] = json!("paired-without-route");
                    data["content"] = json!("ordinary after pairing");
                    assert!(crate::channel_routes::admit(
                        &fixture.ctx, "discord", "A1", session, "H1",
                    ).await.is_none());
                    enqueue_metadata();
                    handle_message_create(
                        &data, "BOT", &reqwest::Client::new(), &provider.token,
                        &fixture.ctx, None, "A1",
                    ).await;
                    assert!(records.lock().unwrap().is_empty());
                    let new_requests = provider.requests();
                    let requests = &new_requests[first_request..];
                    if scope == "dm" {
                        assert!(requests.iter().any(|req| req.path.ends_with("/messages")
                            && req.body["content"].as_str().is_some_and(|text|
                                text.starts_with(crate::channel_routes::SETUP_NOTICE))));
                    } else {
                        assert!(!requests.iter().any(|req| req.path.ends_with("/messages")));
                    }
                    assert!(!requests.iter().any(|req| req.path.ends_with("/typing")
                        || req.path.ends_with("/threads")));
                    assert!(!home.join(crate::artifacts::ARTIFACTS_FILE).exists());
                    assert_eq!(fixture.ctx.session_manager.get_messages(session).await.unwrap().len(), 1);

                    fixture.bind_channel_routes("discord", "A1", "H1", &[session]).await;
                    let route = crate::channel_routes::admit(
                        &fixture.ctx, "discord", "A1", session, "H1",
                    ).await.expect("paired and separately granted");
                    assert_eq!(route.agent(), "alice");
                    assert!(route.matches("discord", "A1", session, "H1"));
                    data["id"] = json!("paired-with-route");
                    enqueue_metadata();
                    handle_message_create(
                        &data, "BOT", &reqwest::Client::new(), &provider.token,
                        &fixture.ctx, None, "A1",
                    ).await;
                    assert_eq!(*records.lock().unwrap(), vec![session.to_owned()]);

                    let (plan, digest) = crate::channel_routes::fixture_plan(home, "discord-revoke", &[]);
                    crate::channel_routes::apply(home, &plan, &digest).unwrap();
                    assert!(!route.current(&fixture.ctx).await);
                    assert!(reopened.runtime_approved_users().await.iter().any(|id| id == subject));
                    data["id"] = json!("paired-after-revoke");
                    enqueue_metadata();
                    handle_message_create(
                        &data, "BOT", &reqwest::Client::new(), &provider.token,
                        &fixture.ctx, None, "A1",
                    ).await;
                    assert_eq!(*records.lock().unwrap(), vec![session.to_owned()]);
                    assert_eq!(fixture.ctx.session_manager.get_messages(session).await.unwrap().len(), 1);

                    assert_eq!(
                        crate::approval::policy_revision(home, "alice").unwrap(),
                        issued_policy,
                        "the fixture must keep the issued policy through pairing and route revocation",
                    );
                    data["id"] = json!("approval");
                    data["content"] = json!(format!("approve {}", id.as_str()));
                    enqueue_metadata();
                    handle_message_create(
                        &data, "BOT", &reqwest::Client::new(), &provider.token,
                        &fixture.ctx, None, "A2",
                    ).await;
                    assert_native_pending(&fixture, &id).await;
                    let mut wrong_sender = data.clone();
                    wrong_sender["author"]["id"] = json!("H2");
                    enqueue_metadata();
                    handle_message_create(
                        &wrong_sender, "BOT", &reqwest::Client::new(), &provider.token,
                        &fixture.ctx, None, "A1",
                    ).await;
                    assert_native_pending(&fixture, &id).await;
                    let first_request = provider.requests().len();
                    enqueue_metadata();
                    handle_message_create(
                        &data, "BOT", &reqwest::Client::new(), &provider.token,
                        &fixture.ctx, None, "A1",
                    ).await;
                    let requests = provider.requests();
                    let outcome: Vec<_> = requests[first_request..].iter()
                        .filter_map(|request| request.body["content"].as_str())
                        .collect();
                    assert!(
                        outcome.iter().any(|text| text.contains("已同意")),
                        "scope={scope} mode={mode}: {outcome:?}",
                    );
                    assert_native_approved(&fixture, &id).await;
                    assert_eq!(*records.lock().unwrap(), vec![session.to_owned()]);
                }
                ordinary_dispatch_probe::remove(&provider.token);
            }
        }
    }
}

#[cfg(test)]
#[path = "channel_decision_route/adapter_tests/discord.rs"]
mod f4_decision_route_tests;

#[cfg(test)]
#[path = "discord/attachment_gate_tests.rs"]
mod attachment_gate_tests;

/// Progress-callback filter: only events a text channel can render
/// (allowlist — Step / ModelInfo / Thinking are dashboard-only and would
/// otherwise reach the customer as an empty or unintended message).
pub(crate) fn forwards_progress(event: &crate::channel_reply::ProgressEvent) -> bool {
    event.is_channel_text()
}

#[cfg(test)]
mod group_context_parent_tests {
    use super::*;

    #[test]
    fn group_context_discord_parent_comes_from_verified_channel() {
        assert_eq!(discord_context_group(&json!({"parent_id":"P1"}), "T1", true).as_deref(), Some("P1"));
        assert_eq!(discord_context_group(&json!({"parent_id":"category"}), "C1", false).as_deref(), Some("C1"));
        assert_eq!(discord_context_group(&json!({}), "T1", true), None);
        assert_eq!(discord_context_group(&json!({"parent_id":""}), "T1", true), None);
    }
}

#[cfg(test)]
mod mail_requester_audience_tests {
    use super::*;

    #[tokio::test]
    async fn mail_requester_discord_requires_verified_individual_dm_type() {
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        for (metadata, expected) in [
            (serde_json::json!({"id":"dm","type":1}), true),
            (serde_json::json!({"id":"dm","type":3}), false),
            (serde_json::json!({"id":"dm","type":0,"guild_id":"guild"}), false),
            (serde_json::json!({"id":"dm"}), false),
            (serde_json::json!({"id":"other","type":1}), false),
        ] {
            provider.enqueue_response("/channels/dm", metadata);
            assert_eq!(discord_private_mail_chat(&reqwest::Client::new(), &provider.token, "dm").await, expected);
        }
        provider.refuse();
        assert!(!discord_private_mail_chat(&reqwest::Client::new(), &provider.token, "dm").await);
    }
}
