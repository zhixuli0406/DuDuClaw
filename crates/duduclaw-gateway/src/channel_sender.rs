//! Channel-native feedback abstraction for Computer Use.
//!
//! Provides a unified `ChannelSender` trait so the `ComputerUseOrchestrator`
//! can send screenshots, text updates, and confirmation requests back to the
//! user's messaging channel without knowing which channel is in use.
//!
//! Supported channels:
//! - Telegram  — Bot API sendMessage / sendPhoto
//! - LINE      — Messaging API push message
//! - Discord   — REST API Create Message + attachment
//! - Slack     — Web API chat.postMessage + files.upload
//! - WhatsApp  — Cloud API messages (text / image via media upload)
//! - Feishu    — Open API send message (text / image)
//! - Google Chat — spaces.messages.create (photo falls back to text notice)
//! - MS Teams  — Bot Connector proactive send (photo falls back to text notice)
//! - WeCom     — message/send + media/upload (text / image)
//! - DingTalk  — sessionWebhook reply (photo falls back to text notice)
//! - WebChat   — WebSocket JSON envelope
//!
//! The user can be on their phone — all interaction happens in-channel,
//! not via a Dashboard.

use crate::isolation_http::LiveRequest;
use std::collections::HashMap;
use std::path::Path;

use async_trait::async_trait;
use base64::Engine;
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tracing::warn;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Error type for channel send operations.
#[derive(Debug)]
pub struct ChannelSendError(pub String);

impl std::fmt::Display for ChannelSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "channel send error: {}", self.0)
    }
}

impl std::error::Error for ChannelSendError {}

/// Inspect an HTTP status for platform-level rejection that a bare
/// `Result<Response, reqwest::Error>` transport check would miss — a revoked
/// token, an unknown chat id, or a bot that was kicked from a channel still
/// completes the HTTP round-trip (status 4xx/5xx), so callers that only
/// `map_err` the `.send_authorized()` future and ignore the response report every one of
/// these as a successful delivery (the exact false-positive `channels.test`
/// exists to close — W0-2). Returns the response body text on success (some
/// callers need it for further platform-specific validation, e.g. Slack/
/// Feishu embed their real `ok`/`code` failure signal in a 200 body).
async fn require_api_success(
    label: &str,
    resp: reqwest::Response,
) -> Result<String, ChannelSendError> {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if status.is_success() {
        Ok(body)
    } else {
        Err(ChannelSendError(format!(
            "{label} API error {status}: {}",
            duduclaw_core::truncate_chars(&body, 300)
        )))
    }
}

/// Slack's HTTP layer returns 200 even on failure — the real success signal
/// is the JSON body's `ok` field (revoked token, `channel_not_found`,
/// `not_in_channel`, … all come back as HTTP 200). Fail-open (`Ok`) when the
/// body doesn't parse as the expected shape rather than mask a 2xx as a
/// failure on a response format change.
fn require_slack_ok(body: &str) -> Result<(), ChannelSendError> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) else {
        return Ok(());
    };
    if parsed.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let err = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown_error");
        return Err(ChannelSendError(format!("Slack API error: {err}")));
    }
    Ok(())
}

/// Feishu embeds its real result in the body's `code` field (0 = success)
/// even on an HTTP 200. Fail-open when the body doesn't parse or carries no
/// `code` at all.
fn require_feishu_code_zero(body: &str) -> Result<(), ChannelSendError> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) else {
        return Ok(());
    };
    if let Some(code) = parsed.get("code").and_then(|v| v.as_i64()) {
        check_feishu_code(&parsed, code)?;
    }
    Ok(())
}

fn check_feishu_code(parsed: &serde_json::Value, code: i64) -> Result<(), ChannelSendError> {
    if code != 0 {
        let msg = parsed
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown_error");
        return Err(ChannelSendError(format!("Feishu API error {code}: {msg}")));
    }
    Ok(())
}

async fn require_feishu_document_receipt(
    label: &str,
    response: reqwest::Response,
) -> Result<serde_json::Value, ChannelSendError> {
    let body = require_api_success(label, response).await?;
    let parsed: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| ChannelSendError(format!("{label} response parse failed: {err}")))?;
    let code = parsed
        .get("code")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| ChannelSendError(format!("{label} response has no integer code")))?;
    check_feishu_code(&parsed, code)?;
    Ok(parsed)
}

// ---------------------------------------------------------------------------
// Confirmation reply system
// ---------------------------------------------------------------------------

/// Global registry of pending confirmations.
///
/// When a sender calls `request_confirmation()`, it registers a oneshot channel
/// here keyed by the user/chat ID. When the channel handler receives the user's
/// reply (「確認」「好」「yes」or 「取消」「no」), it calls `resolve_confirmation()`
/// which sends the result through the oneshot.
static CONFIRMATION_REGISTRY: std::sync::OnceLock<Mutex<HashMap<String, PendingConfirmation>>> =
    std::sync::OnceLock::new();

/// One registered waiter: a unique id (so a guard only ever removes its own
/// entry) and the oneshot its reply resolves.
type PendingConfirmation = (u64, oneshot::Sender<bool>);

fn confirmation_registry() -> &'static Mutex<HashMap<String, PendingConfirmation>> {
    CONFIRMATION_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Removes a waiter's registry entry when the wait ends, however it ends —
/// a reply, the timeout, or the waiting future being dropped (a cancelled
/// request). Without it a dropped waiter left its entry behind and every
/// later confirmation for that chat answered "already pending" until someone
/// replied.
struct PendingConfirmationGuard {
    user_id: String,
    id: u64,
}

impl Drop for PendingConfirmationGuard {
    fn drop(&mut self) {
        fn remove_own(reg: &mut HashMap<String, PendingConfirmation>, user_id: &str, id: u64) {
            if reg.get(user_id).is_some_and(|(entry, _)| *entry == id) {
                reg.remove(user_id);
            }
        }
        match confirmation_registry().try_lock() {
            Ok(mut reg) => remove_own(&mut reg, &self.user_id, self.id),
            Err(_) => {
                let (user_id, id) = (std::mem::take(&mut self.user_id), self.id);
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        remove_own(&mut *confirmation_registry().lock().await, &user_id, id);
                    });
                }
            }
        }
    }
}

/// Wait for a user's confirmation reply with timeout.
///
/// Called by `ChannelSender::request_confirmation()`. Registers a oneshot
/// and waits for the channel handler to call `resolve_confirmation()`.
pub async fn wait_for_confirmation(
    user_id: &str,
    timeout_secs: u64,
) -> Result<bool, ChannelSendError> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let (tx, rx) = oneshot::channel();
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _guard = {
        // L33: don't clobber an in-flight confirmation for the same user. The
        // previous code overwrote the prior oneshot, so the first waiter was
        // silently dropped (its sender freed → it resolved as "declined").
        // Reject the new request instead and let the caller retry later. An
        // entry whose waiter is gone (receiver dropped) is stale and replaced.
        let mut reg = confirmation_registry().lock().await;
        if reg.get(user_id).is_some_and(|(_, pending)| !pending.is_closed()) {
            return Err(ChannelSendError(format!(
                "a confirmation is already pending for user {user_id}"
            )));
        }
        reg.insert(user_id.to_string(), (id, tx));
        PendingConfirmationGuard { user_id: user_id.to_string(), id }
    };

    match tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(confirmed)) => Ok(confirmed),
        // Sender dropped — treat as declined.
        Ok(Err(_)) => Ok(false),
        // Timeout — the guard removes the entry; treat as declined.
        Err(_) => Ok(false),
    }
}

/// Resolve a pending confirmation from a user's reply.
///
/// Called by channel message handlers (Telegram, LINE, etc.) when the user
/// replies to a confirmation prompt. The reply text is matched against
/// known confirmation/denial words.
///
/// L33: only a CLEAR yes or CLEAR no is treated as a decision. An ambiguous
/// message (anything that is neither an affirmation nor a denial) is left
/// pending — previously any non-affirmative text consumed the confirmation and
/// resolved it as "declined", so an unrelated message cancelled the prompt.
///
/// Returns `true` only when the reply was decisive and consumed the pending
/// confirmation. Returns `false` when there was no pending confirmation OR the
/// reply was ambiguous (the confirmation stays pending).
pub async fn resolve_confirmation(user_id: &str, reply_text: &str) -> bool {
    let decision = if is_confirmation_reply(reply_text) {
        Some(true)
    } else if is_denial_reply(reply_text) {
        Some(false)
    } else {
        None // ambiguous — leave pending
    };

    let Some(confirmed) = decision else {
        return false;
    };

    // Only remove the pending sender once we know the reply is decisive.
    let sender = confirmation_registry().lock().await.remove(user_id);
    if let Some((_, tx)) = sender {
        let _ = tx.send(confirmed);
        true
    } else {
        false
    }
}

/// Check if a reply text is a positive confirmation.
fn is_confirmation_reply(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    matches!(
        t.as_str(),
        "yes"
            | "y"
            | "ok"
            | "sure"
            | "confirm"
            | "好"
            | "確認"
            | "繼續"
            | "可以"
            | "對"
            | "はい"
            | "うん"
    )
}

/// Check if a reply text is a clear denial.
fn is_denial_reply(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    matches!(
        t.as_str(),
        "no" | "n"
            | "cancel"
            | "stop"
            | "nope"
            | "abort"
            | "取消"
            | "否"
            | "不"
            | "不要"
            | "停"
            | "いいえ"
            | "やめて"
    )
}

/// Check if there are any pending confirmations for a user.
pub async fn has_pending_confirmation(user_id: &str) -> bool {
    confirmation_registry()
        .lock()
        .await
        .get(user_id)
        .is_some_and(|(_, pending)| !pending.is_closed())
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Abstraction for sending messages/photos back to a messaging channel.
///
/// Implementations exist for each of the 7 supported channels.
/// The orchestrator holds a `&dyn ChannelSender` and uses it to report
/// screenshots, progress, and confirmations.
#[async_trait]
pub trait ChannelSender: Send + Sync {
    fn home_dir(&self) -> Option<&Path> {
        None
    }

    /// Send a text message to the channel.
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError>;

    /// Attach the originating operation to failure telemetry.
    async fn send_text_context(&self, text: &str, _kind: &str, _ref_id: &str) -> Result<(), ChannelSendError> {
        self.send_text(text).await
    }

    /// Return ledger receipt keys after successful delivery, when supported.
    /// LINE and WhatsApp keys include the sending account scope.
    async fn send_text_receipt(&self, text: &str, kind: &str, ref_id: &str) -> Result<Vec<String>, ChannelSendError> {
        self.send_text_context(text, kind, ref_id).await?;
        Ok(Vec::new())
    }

    /// Send a photo (PNG bytes) with an optional caption.
    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError>;

    /// Send an arbitrary document (WP1.3 — the `📎DELIVER:` outbound path).
    ///
    /// `data` is the raw file bytes, `filename` the name to present, `mime` the
    /// content type. The default implementation degrades to a text notice so a
    /// channel with no native file API (LINE, Teams, Google Chat, …) still tells
    /// the user the deliverable exists; channels with real upload APIs override
    /// this. `_mime` is unused by the fallback but part of the contract for
    /// overrides.
    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        _mime: &str,
    ) -> Result<(), ChannelSendError> {
        // WP-9B: this default only fires when the concrete sender has no
        // real `send_document` override — i.e. the channel genuinely has no
        // native file-upload API wired. Previously this degraded to a text
        // notice with zero trace, indistinguishable from an unimplemented
        // override that SHOULD exist. Log it against the capability table so
        // "known unsupported" and "someone forgot to override" stay visible.
        crate::channel_capabilities::log_unsupported(
            self.channel_type(),
            crate::channel_capabilities::Capability::FileUpload,
            "send_document: no native override, degrading to text notice",
        );
        self.send_text(&delivery_notice(
            self.home_dir(),
            filename,
            DeliveryNotice::Unsupported { kb: data.len() / 1024, archived: false },
        )).await
    }

    /// Deliver a staged file with its verified dashboard archive status.
    async fn send_document_with_archive(
        &self,
        data: &[u8],
        filename: &str,
        mime: &str,
        archived: bool,
    ) -> Result<(), ChannelSendError> {
        if matches!(self.channel_type(), "line" | "teams" | "wecom" | "dingtalk") {
            crate::channel_capabilities::log_unsupported(
                self.channel_type(),
                crate::channel_capabilities::Capability::FileUpload,
                "send_document_with_archive: no native upload, degrading to text notice",
            );
            let notice = if archived {
                DeliveryNotice::Unsupported { kb: data.len() / 1024, archived }
            } else {
                DeliveryNotice::Failed { archived }
            };
            return self.send_text(&delivery_notice(self.home_dir(), filename, notice)).await;
        }
        self.send_document(data, filename, mime).await
    }

    /// Request confirmation from the user and wait for their reply.
    ///
    /// Returns `true` if the user confirmed, `false` otherwise.
    /// Times out after `timeout_secs` (default: 60s).
    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<bool, ChannelSendError>;

    /// Channel type identifier (e.g., "telegram", "line").
    fn channel_type(&self) -> &'static str;
}

// ---------------------------------------------------------------------------
// Factory
// ---------------------------------------------------------------------------

/// Channel identifier for sender construction.
#[derive(Debug, Clone)]
pub struct ChannelTarget {
    /// Channel type: "telegram", "line", "discord", "slack", "whatsapp",
    /// "feishu", "googlechat", "teams", "wecom", "dingtalk", "webchat"
    pub(crate) channel_type: String,
    /// Chat/channel/room ID in that platform.
    pub(crate) chat_id: String,
    /// Bot token or access token for the platform.
    pub(crate) token: String,
    /// Additional platform-specific identifier (e.g., WhatsApp phone_number_id, Discord user_id).
    pub(crate) extra_id: Option<String>,
}

/// Channels whose senders resolve their own credentials from global config
/// at send time (multi-field credentials like corpid+corpsecret+agentid, or
/// a service-account JSON key / Bot Framework app id+password), so
/// `ChannelTarget.token` is ignored and a `<channel>_bot_token` lookup
/// must NOT gate delivery for them (cron notifications, OTP).
///
/// Marker-field presence for these channels is checked via
/// [`self_config_marker_field`].
pub fn sender_self_configures(channel_type: &str) -> bool {
    matches!(channel_type, "wecom" | "dingtalk" | "googlechat" | "teams")
}

/// The config.toml `[channels]` field whose presence proves a
/// self-configuring channel is actually set up (enc-aware lookup is the
/// caller's job). `None` for channels that use a plain bot token.
pub fn self_config_marker_field(channel_type: &str) -> Option<&'static str> {
    match channel_type {
        "wecom" => Some("wecom_corp_secret"),
        "dingtalk" => Some("dingtalk_app_secret"),
        "googlechat" => Some("googlechat_service_account_json"),
        "teams" => Some("teams_app_password"),
        _ => None,
    }
}

/// Create a `Box<dyn ChannelSender>` for the given channel target.
///
/// This is the primary entry point for the orchestrator to obtain a sender
/// without knowing the specific channel implementation.
pub fn create_sender(target: &ChannelTarget, http: reqwest::Client) -> Box<dyn ChannelSender> {
    create_sender_for_home(&duduclaw_core::platform::duduclaw_home(), target, http)
}

pub fn create_sender_for_home(home_dir: &Path, target: &ChannelTarget, http: reqwest::Client) -> Box<dyn ChannelSender> {
    if let Err(message) = crate::product_policy::require_channel(home_dir, &target.channel_type) {
        return Box::new(PolicyBlockedSender { message });
    }
    match target.channel_type.as_str() {
        "telegram" => Box::new(TelegramSender {
            home_dir: home_dir.to_path_buf(),
            bot_token: target.token.clone(),
            chat_id: target.chat_id.clone(),
            thread: None,
            http,
        }),
        "line" => Box::new(LineSender {
            home_dir: home_dir.to_path_buf(),
            access_token: target.token.clone(),
            user_id: target.chat_id.clone(),
            http,
        }),
        "discord" => Box::new(DiscordSender {
            bot_token: target.token.clone(),
            channel_id: target.chat_id.clone(),
            user_id: target.extra_id.clone().unwrap_or_default(),
            http,
        }),
        "slack" => Box::new(SlackSender {
            bot_token: target.token.clone(),
            channel_id: target.chat_id.clone(),
            user_id: target.extra_id.clone().unwrap_or_default(),
            thread: None,
            http,
        }),
        "whatsapp" => Box::new(WhatsAppSender {
            access_token: target.token.clone(),
            phone_number_id: target.extra_id.clone().unwrap_or_default(),
            to: target.chat_id.clone(),
            http,
        }),
        "feishu" => Box::new(FeishuSender {
            home_dir: home_dir.to_path_buf(),
            access_token: target.token.clone(),
            chat_id: target.chat_id.clone(),
            http,
        }),
        // Google Chat / Teams / WeCom / DingTalk credentials all live in
        // global config, not on `ChannelTarget` (service-account JSON,
        // Bot Framework app id/password, corpid+corpsecret+agentid — none
        // of them fit the single-`token` shape). Resolve via the canonical
        // home dir so factory-built senders (cron notifications, OTP,
        // computer use) deliver instead of silently falling through to
        // NullSender — this match previously had no arm for "googlechat" /
        // "teams" at all, so any caller building a plain `ChannelTarget`
        // for those two channels got a NullSender whose `send_text` always
        // returns `Ok(())`, i.e. a message that was never sent looked
        // identical to one that was (handlers.rs::send_channel_test_message
        // and this module's own `send_plain_text` each grew a dedicated
        // workaround to route around this gap via `create_googlechat_sender`
        // / `create_teams_sender` directly — this arm closes it for every
        // other caller of the generic factory, e.g. cron_scheduler.rs).
        "googlechat" => create_googlechat_sender(
            home_dir.to_path_buf(),
            target.chat_id.clone(),
            target.extra_id.clone().unwrap_or_default(),
        ),
        "teams" => create_teams_sender(
            home_dir.to_path_buf(),
            target.chat_id.clone(),
            target.extra_id.clone().unwrap_or_default(),
        ),
        "wecom" => Box::new(WeComSender {
            home_dir: home_dir.to_path_buf(),
            touser: target.chat_id.clone(),
        }),
        "dingtalk" => Box::new(DingTalkSender {
            home_dir: home_dir.to_path_buf(),
            conversation_id: target.chat_id.clone(),
            user_id: target.extra_id.clone().unwrap_or_default(),
        }),
        "webchat" => {
            warn!(
                "WebChat sender created via generic factory — use create_webchat_sender() with event_tx for full functionality"
            );
            Box::new(WebChatSender {
                session_id: target.chat_id.clone(),
                event_tx: None,
            })
        }
        _ => {
            warn!(channel = %target.channel_type, "Unknown channel type, using NullSender");
            Box::new(NullSender)
        }
    }
}


// ---------------------------------------------------------------------------
// Decision-card transports (O5)
//
// The two send primitives every notification source shares. They used to live
// in `goal_notify.rs`, which made every other notifier import the goal module
// to reach them; the capability is a channel transport, so it lives with the
// channel transports. `channel_capabilities::interactive_buttons` mirrors
// the set of channels `send_with_markup` has an arm for, plus Google Chat,
// whose goal cards are sent by `decision_notify::deliver_now_as` through
// `googlechat::send_card_to_space_as` (HTTP transport only).
// ---------------------------------------------------------------------------

/// Send a message carrying inline buttons on one of the four button-capable
/// channels. `markup` is the platform-native structure from
/// [`crate::channel_format::decision_markup`].
///
/// O5 (2026-09-29): moved here from `goal_notify.rs`. It was never
/// goal-specific — `decision_notify`, `approval_notify` and `install_notify`
/// all reached into the goal module for it. One tested implementation of the
/// Discord DM-open dance / Slack block shape / LINE push envelope lives with
/// the other channel transports; `notify_push::push` is the only production
/// caller path.
///
/// Returns the pushed message's identity ([`crate::decision_card::PushedMessage`])
/// when the platform's response makes one available — `None` on LINE (no
/// stable editable message id, and LINE cannot edit messages regardless, see
/// `decision_card`) or when the response body doesn't parse as expected
/// (never treated as a send failure — capturing the id is a best-effort
/// extra, not required for delivery). Callers persist it via
/// `decision_message_store::record_card_message` so a later decide can edit
/// this exact card in place.
/// The exact JSON passed to providers for button cards. Untrusted cards use
/// plain text where supported, disable mentions, and suppress URL previews.
pub(crate) fn card_message_payload(
    channel: &str, chat_id: &str, text: &str, markup: serde_json::Value, untrusted: bool,
) -> Result<serde_json::Value, String> {
    let mut body = match channel {
        "telegram" => json!({ "chat_id": chat_id, "text": text, "reply_markup": markup }),
        "slack" => json!({ "channel": chat_id, "text": text, "blocks": [
            { "type": "section", "text": { "type": "mrkdwn", "text": text } }, markup,
        ] }),
        "discord" => json!({ "content": text, "components": if markup.is_array() { markup } else { json!([markup]) } }),
        "line" => json!({ "to": chat_id, "messages": [{ "type": "text", "text": text, "quickReply": markup }] }),
        "googlechat" if untrusted => json!({
            "text": text,
            "markupSyntax": crate::googlechat::GOOGLE_CHAT_MARKUP_SYNTAX_CHAT,
        }),
        _ => return Err("unsupported card channel".into()),
    };
    if untrusted {
        match channel {
            "telegram" => body["link_preview_options"] = json!({ "is_disabled": true }),
            "slack" => {
                body["blocks"][0]["text"] = json!({ "type": "plain_text", "text": text, "emoji": false });
                body["mrkdwn"] = json!(false);
                body["parse"] = json!("none");
                body["unfurl_links"] = json!(false);
                body["unfurl_media"] = json!(false);
            }
            "discord" => {
                body["allowed_mentions"] = json!({ "parse": [], "users": [], "roles": [], "replied_user": false });
                body["flags"] = json!(4); // SUPPRESS_EMBEDS
            }
            _ => {}
        }
    }
    Ok(body)
}

pub(crate) async fn send_untrusted_card(
    home: &Path, http: &reqwest::Client, channel: &str, token: &str, chat_id: &str,
    text: &str, markup: Option<serde_json::Value>,
) -> Result<Option<crate::decision_card::PushedMessage>, String> {
    if channel == "googlechat" {
        let body = card_message_payload(channel, chat_id, text, serde_json::Value::Null, true)?;
        let name = crate::googlechat::send_untrusted_card(home, chat_id, body).await?;
        return Ok(name.map(|message_id| crate::decision_card::PushedMessage {
            edit_chat_id: chat_id.to_owned(), message_id,
        }));
    }
    let markup = markup.ok_or_else(|| "unsupported card channel".to_string())?;
    send_with_markup_inner(http, channel, token, chat_id, text, markup, true).await
}

pub(crate) async fn send_with_markup(
    http: &reqwest::Client,
    channel: &str,
    token: &str,
    chat_id: &str,
    text: &str,
    markup: serde_json::Value,
) -> Result<Option<crate::decision_card::PushedMessage>, String> {
    send_with_markup_inner(http, channel, token, chat_id, text, markup, false).await
}

async fn send_with_markup_inner(
    http: &reqwest::Client, channel: &str, token: &str, chat_id: &str, text: &str,
    markup: serde_json::Value, untrusted: bool,
) -> Result<Option<crate::decision_card::PushedMessage>, String> {
    send_question_inner(http, channel, token, chat_id, text, Some(markup), untrusted, None, false, false).await
}

/// Owner-question delivery must never reinterpret a user id as a channel id
/// after a failed Discord DM lookup. Preserve private Slack thread placement.
pub(crate) async fn send_owner_question(
    http: &reqwest::Client, channel: &str, token: &str, chat_id: &str, text: &str,
    markup: Option<serde_json::Value>, thread: Option<&str>, direct: bool,
) -> Result<Option<crate::decision_card::PushedMessage>, String> {
    send_question_inner(http, channel, token, chat_id, text, markup, true, thread, true, direct).await
}

async fn send_question_inner(
    http: &reqwest::Client, channel: &str, token: &str, chat_id: &str, text: &str,
    markup: Option<serde_json::Value>, untrusted: bool, thread: Option<&str>, strict_dm: bool, direct: bool,
) -> Result<Option<crate::decision_card::PushedMessage>, String> {
    let plain = markup.is_none();
    let mut body = card_message_payload(channel, chat_id, text, markup.unwrap_or(serde_json::Value::Null), untrusted)?;
    if plain {
        match channel {
            "slack" => { body.as_object_mut().unwrap().remove("blocks"); }
            "discord" => { body.as_object_mut().unwrap().remove("components"); }
            "telegram" => { body.as_object_mut().unwrap().remove("reply_markup"); }
            "line" => { body["messages"][0].as_object_mut().unwrap().remove("quickReply"); }
            _ => {}
        }
    }
    if channel == "slack" {
        if let Some(thread) = thread {
            if thread.is_empty() || !thread.bytes().all(|b| b.is_ascii_digit() || b == b'.') { return Err("invalid Slack thread".into()); }
            body["thread_ts"] = json!(thread);
        }
    }
    match channel {
        "telegram" => {
            let url = format!("{}/sendMessage", crate::telegram::telegram_poll_api_base(token));
            let resp = http
                .post(&url)
                .json(&body)
                .send_authorized()
                .await
                // WP12: reqwest's Display embeds the URL, which carries the bot token.
                .map_err(|e| crate::secret_redact::redact_secrets(&e.to_string()).into_owned())?;
            if !resp.status().is_success() {
                return Err(format!("telegram HTTP {}", resp.status()));
            }
            let data: serde_json::Value = resp.json().await.unwrap_or_default();
            let mid = data
                .get("result")
                .and_then(|r| r.get("message_id"))
                .and_then(|v| v.as_i64());
            Ok(mid.map(|m| crate::decision_card::PushedMessage {
                edit_chat_id: chat_id.to_string(),
                message_id: m.to_string(),
            }))
        }
        "slack" => {
            let resp = http
                .post("https://slack.com/api/chat.postMessage")
                .bearer_auth(token)
                .json(&body)
                .send_authorized()
                .await
                .map_err(|e| e.to_string())?;
            let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if data.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                return Err(format!(
                    "slack chat.postMessage: {}",
                    data.get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                ));
            }
            let ts = data.get("ts").and_then(|v| v.as_str()).map(str::to_string);
            let edit_chat_id = data.get("channel").and_then(|v| v.as_str()).unwrap_or(chat_id).to_owned();
            Ok(ts.map(|t| crate::decision_card::PushedMessage {
                edit_chat_id,
                message_id: t,
            }))
        }
        "discord" => {
            // The linked id is the USER id — open (or reuse) the bot↔user DM
            // channel first; fall back to treating it as a channel id.
            let dm_channel = if strict_dm && direct {
                chat_id.to_owned()
            } else if strict_dm {
                let result = http.post("https://discord.com/api/v10/users/@me/channels")
                    .header("Authorization", format!("Bot {token}"))
                    .json(&json!({"recipient_id":chat_id})).send_authorized().await.map_err(|e| e.to_string())?;
                if !result.status().is_success() { return Err("Discord DM lookup refused".into()); }
                let data: serde_json::Value = result.json().await.map_err(|e| e.to_string())?;
                if data["type"].as_u64() != Some(1)
                    || !data["recipients"].as_array().is_some_and(|people| people.len() == 1 && people[0]["id"].as_str() == Some(chat_id)) {
                    return Err("Discord recipient is not the owner's DM".into());
                }
                data["id"].as_str().filter(|id| !id.is_empty()).ok_or("Discord DM id missing")?.to_owned()
            } else { match http
                .post("https://discord.com/api/v10/users/@me/channels")
                .header("Authorization", format!("Bot {token}"))
                .json(&json!({ "recipient_id": chat_id }))
                .send_authorized()
                .await
            {
                Ok(resp) if resp.status().is_success() => resp
                    .json::<serde_json::Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_string))
                    .unwrap_or_else(|| chat_id.to_string()),
                _ => chat_id.to_string(),
            } };
            let url = format!("https://discord.com/api/v10/channels/{dm_channel}/messages");
            let resp = http
                .post(&url)
                .header("Authorization", format!("Bot {token}"))
                .json(&body)
                .send_authorized()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("discord HTTP {}", resp.status()));
            }
            let data: serde_json::Value = resp.json().await.unwrap_or_default();
            let mid = data.get("id").and_then(|v| v.as_str()).map(str::to_string);
            Ok(mid.map(|m| crate::decision_card::PushedMessage {
                edit_chat_id: dm_channel.clone(),
                message_id: m,
            }))
        }
        "line" => {
            let resp = http
                .post(crate::line::line_api_url("/message/push"))
                .bearer_auth(token)
                .json(&body)
                .send_authorized()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("line HTTP {}", resp.status()));
            }
            // LINE messages are not editable (`channel_editable` excludes it,
            // so collapse never tries), but the sent message id IS worth
            // recording: quoting the card in a reply carries
            // `quotedMessageId`, which is how text-reply decisions (WP1.6)
            // find their card.
            let data: serde_json::Value = resp.json().await.unwrap_or_default();
            let mid = data
                .get("sentMessages")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|m| m.get("id"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            Ok(mid.map(|m| crate::decision_card::PushedMessage {
                edit_chat_id: chat_id.to_string(),
                message_id: m,
            }))
        }
        other => Err(format!("channel {other} has no button sender")),
    }
}

/// Send plain text to a channel via the shared sender factory. Returns whether
/// delivery succeeded. Best-effort (logs, never panics).
///
/// O5: moved here from `goal_notify.rs` alongside [`send_with_markup`] — six
/// modules outside the goal loop were already calling it.
///
/// `channel_sender::create_sender`'s generic factory has no branch for
/// `googlechat`/`teams` (their credentials live in global/home-dir config,
/// not on a `ChannelTarget`) and falls through to `NullSender`, whose
/// `send_text` always returns `Ok(())` — a message that was never sent looks
/// identical to one that was. Dispatch those two through their dedicated
/// constructors instead, mirroring `handlers.rs::send_channel_test_message`
/// (the same factory-gap fix, already shipped for the `channels.test`
/// button). `token` is unused on those two branches — `GoogleChatSender` /
/// `TeamsSender` resolve their own credentials from `home_dir`.
pub(crate) async fn send_plain_text(
    home_dir: &Path,
    http: &reqwest::Client,
    channel: &str,
    token: &str,
    chat_id: &str,
    text: &str,
) -> bool {
    if channel == "telegram" {
        if crate::product_policy::require_channel(home_dir, channel).is_err() { return false; }
        return match crate::telegram_send::send(http, &crate::telegram::telegram_poll_api_base(token),
            chat_id, text, crate::telegram_send::Format::Plain,
            crate::telegram_send::Options::new(home_dir, "notify", chat_id)).await {
            Ok(()) => true,
            Err(error) => { warn!(%error, "channel-sender: plain send failed"); false }
        };
    }
    let sender: Box<dyn ChannelSender> = match channel {
        "googlechat" => create_googlechat_sender(
            home_dir.to_path_buf(),
            chat_id.to_string(),
            String::new(),
        ),
        "teams" => create_teams_sender(
            home_dir.to_path_buf(),
            chat_id.to_string(),
            String::new(),
        ),
        _ => {
            let target = ChannelTarget {
                channel_type: channel.to_string(),
                chat_id: chat_id.to_string(),
                token: token.to_string(),
                extra_id: None,
            };
            create_sender_for_home(home_dir, &target, http.clone())
        }
    };
    match sender.send_text(text).await {
        Ok(()) => true,
        Err(e) => {
            warn!(%channel, error = %e, "channel-sender: plain send failed");
            false
        }
    }
}

/// Validate a Discord channel ID (must be a numeric snowflake — plain digits,
/// no traversal / injection characters). Shared by every caller that builds a
/// `ChannelTarget` for Discord from external input (reminders, autopilot
/// notify rules, the MCP `send_message` tool).
///
/// Thin re-export of the single duduclaw-core implementation (WP-4C — this
/// used to be its own weaker check with no length cap or all-zero rejection,
/// duplicating `autopilot_engine::is_discord_snowflake`'s stricter logic).
/// Kept as a named function here (rather than switching every call site to
/// `duduclaw_core::is_valid_discord_snowflake` directly) because this name is
/// already part of the crate's public surface — re-exported through
/// `reminder_scheduler::is_valid_discord_chat_id` and imported by
/// `duduclaw-cli`'s MCP handler.
pub fn is_valid_discord_chat_id(chat_id: &str) -> bool {
    duduclaw_core::is_valid_discord_snowflake(chat_id)
}

/// Resolve the [`ChannelTarget`] for a `(channel, chat_id)` pair by reading
/// credentials from `config.toml` (`home_dir`). This is the single shared
/// resolution path for every "push a message to a channel" caller —
/// `reminder_scheduler::send_channel_message`, `autopilot_engine`'s `notify`
/// action, and the MCP `send_message` tool all call this instead of each
/// hand-rolling their own per-channel token lookup (previously three
/// independent hardcoded whitelists, each missing a different subset of the
/// 10 bot-pushable channels).
///
/// Mirrors `cron_scheduler.rs::deliver_cron_result`'s self-configuring-
/// channel handling (WeCom/DingTalk/Google Chat/Teams read multi-field
/// credentials straight from `home_dir` at send time — the sender ignores
/// `ChannelTarget.token` for those four, so "is there a token" becomes "is
/// the marker field set", same as `goal_notify::channel_token`'s BUG-1 fix).
///
/// WebChat is deliberately refused rather than routed through the generic
/// factory: it is a session-scoped WebSocket connection with no persistent
/// bot identity, and [`create_sender`]'s WebChat arm built without an
/// `event_tx` silently no-ops `send_text` — a background scheduler / rule
/// engine / stateless MCP call with no live connection reference must not
/// report that as a successful delivery.
pub async fn resolve_channel_target(
    home_dir: &std::path::Path,
    channel: &str,
    chat_id: &str,
) -> Result<ChannelTarget, String> {
    crate::product_policy::require_channel(home_dir, channel)?;
    if channel == "webchat" {
        return Err(
            "webchat is not supported here — no persistent session to deliver into".to_string(),
        );
    }

    if sender_self_configures(channel) {
        let marker = self_config_marker_field(channel)
            .expect("self-configuring channel must declare a marker field");
        let present = if channel == "googlechat" {
            crate::agent_channels::gchat_spaces::has_sending_app(home_dir, None, chat_id).await
        } else {
            crate::config_crypto::read_encrypted_config_field(home_dir, "channels", marker)
                .await.map(|v| !v.is_empty()).unwrap_or(false)
        };
        if !present {
            return Err(format!(
                "channel {channel} is not configured (missing `{marker}` in config.toml [channels])"
            ));
        }
        return Ok(ChannelTarget {
            channel_type: channel.to_string(),
            chat_id: chat_id.to_string(),
            token: String::new(), // factory-built {channel} sender ignores this
            extra_id: None,
        });
    }

    if channel == "whatsapp" {
        let token = crate::config_crypto::read_encrypted_config_field(
            home_dir,
            "channels",
            "whatsapp_access_token",
        )
        .await
        .unwrap_or_default();
        let phone_id = crate::config_crypto::read_encrypted_config_field(
            home_dir,
            "channels",
            "whatsapp_phone_number_id",
        )
        .await
        .unwrap_or_default();
        if token.is_empty() || phone_id.is_empty() {
            return Err(
                "whatsapp_access_token / whatsapp_phone_number_id not configured".to_string(),
            );
        }
        return Ok(ChannelTarget {
            channel_type: channel.to_string(),
            chat_id: chat_id.to_string(),
            token,
            extra_id: Some(phone_id),
        });
    }

    if channel == "feishu" {
        let app_id = crate::config_crypto::read_encrypted_config_field(
            home_dir,
            "channels",
            "feishu_app_id",
        )
        .await
        .unwrap_or_default();
        let app_secret = crate::config_crypto::read_encrypted_config_field(
            home_dir,
            "channels",
            "feishu_app_secret",
        )
        .await
        .unwrap_or_default();
        if app_id.is_empty() || app_secret.is_empty() {
            return Err("feishu_app_id / feishu_app_secret not configured".to_string());
        }
        // Feishu's messages API needs a short-lived tenant_access_token, not
        // the raw app_id/app_secret — fetched fresh per call (this path is
        // not hot enough to need caching, mirrors dispatcher.rs's identical
        // forward-path fetch).
        let http = reqwest::Client::new();
        crate::egress_client::builtin_dispatch_started();
        let resp = http
            .post("https://open.feishu.cn/open-apis/auth/v3/tenant_access_token/internal")
            .json(&serde_json::json!({ "app_id": app_id, "app_secret": app_secret }))
            .send_authorized()
            .await
            .map_err(|e| format!("feishu token: {e}"))?;
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("feishu token parse: {e}"))?;
        let token = body
            .get("tenant_access_token")
            .and_then(|v| v.as_str())
            .ok_or("feishu: no tenant_access_token in response")?
            .to_string();
        return Ok(ChannelTarget {
            channel_type: channel.to_string(),
            chat_id: chat_id.to_string(),
            token,
            extra_id: None,
        });
    }

    // telegram / line / discord / slack — single `<channel>_bot_token`
    // field, per `otp_delivery::token_field`'s canonical mapping.
    if channel == "discord" && !is_valid_discord_chat_id(chat_id) {
        return Err(format!(
            "Invalid Discord channel ID: '{chat_id}' (must be numeric)"
        ));
    }
    let field = crate::otp_delivery::token_field(channel)
        .ok_or_else(|| format!("Unknown channel: {channel}"))?;
    let token = crate::config_crypto::read_encrypted_config_field(home_dir, "channels", field)
        .await
        .unwrap_or_default();
    if token.is_empty() {
        return Err(format!("{field} not configured"));
    }
    Ok(ChannelTarget {
        channel_type: channel.to_string(),
        chat_id: chat_id.to_string(),
        token,
        extra_id: None,
    })
}

// ===========================================================================
// 1. Telegram
// ===========================================================================

/// Telegram channel sender — Bot API `sendMessage` / `sendPhoto`.
pub struct TelegramSender {
    pub(crate) home_dir: std::path::PathBuf,
    pub(crate) bot_token: String,
    pub(crate) chat_id: String,
    pub(crate) thread: Option<i64>,
    pub(crate) http: reqwest::Client,
}

#[async_trait]
impl ChannelSender for TelegramSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        self.send_text_context(text, "notify", &self.chat_id).await
    }

    async fn send_text_context(&self, text: &str, kind: &str, ref_id: &str) -> Result<(), ChannelSendError> {
        let mut options = crate::telegram_send::Options::new(&self.home_dir, kind, ref_id);
        options.thread = self.thread;
        crate::telegram_send::send(&self.http, &crate::telegram::telegram_poll_api_base(&self.bot_token),
            &self.chat_id, text, if kind == "otp" { crate::telegram_send::Format::Plain }
                else { crate::telegram_send::Format::MarkdownHtml },
            options)
            .await.map_err(|e| ChannelSendError(e.to_string()))
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        let url = format!("{}/sendPhoto", crate::telegram::telegram_poll_api_base(&self.bot_token));
        let part = reqwest::multipart::Part::bytes(png_data.to_vec())
            .file_name("screenshot.png")
            .mime_str("image/png")
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("chat_id", self.chat_id.clone())
            .text("caption", caption.to_string())
            .part("photo", part);
        let form = match self.thread { Some(thread) => form.text("message_thread_id", thread.to_string()), None => form };
        self.http
            .post(&url)
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| {
                ChannelSendError(format!(
                    "Telegram sendPhoto: {}",
                    crate::secret_redact::redact_secrets(&e.to_string())
                ))
            })?;
        Ok(())
    }

    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<(), ChannelSendError> {
        let url = format!(
            "{}/sendDocument",
            crate::telegram::telegram_poll_api_base(&self.bot_token)
        );
        let part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str(mime)
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("chat_id", self.chat_id.clone())
            .part("document", part);
        let form = match self.thread { Some(thread) => form.text("message_thread_id", thread.to_string()), None => form };
        self.http
            .post(&url)
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| {
                ChannelSendError(format!(
                    "Telegram sendDocument: {}",
                    crate::secret_redact::redact_secrets(&e.to_string())
                ))
            })?;
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        wait_for_confirmation(&self.chat_id, _timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "telegram"
    }
}

// ===========================================================================
// 2. LINE
// ===========================================================================

/// LINE channel sender — Messaging API `push message`.
pub struct LineSender {
    home_dir: std::path::PathBuf,
    pub(crate) access_token: String,
    pub(crate) user_id: String,
    pub(crate) http: reqwest::Client,
}

#[async_trait]
impl ChannelSender for LineSender {
    fn home_dir(&self) -> Option<&Path> {
        Some(&self.home_dir)
    }

    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        self.send_text_receipt(text, "notify", "").await.map(|_| ())
    }

    async fn send_text_receipt(&self, text: &str, _kind: &str, _ref_id: &str) -> Result<Vec<String>, ChannelSendError> {
        let resp = self
            .http
            .post(crate::line::line_api_url("/message/push"))
            .bearer_auth(&self.access_token)
            .json(&serde_json::json!({
                "to": self.user_id,
                "messages": [{"type": "text", "text": text}]
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("LINE push: {e}")))?;
        let body = require_api_success("LINE", resp).await?;
        let ids: Vec<String> = text_receipt_ids("line", &body).into_iter().map(|id|
            crate::conversation_ledger::quote::account_message_id("line", &self.access_token, &id)).collect();
        crate::conversation_ledger::delivery::note_receipts(&ids);
        Ok(ids)
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        // LINE Blob Upload API: upload image content → get message content for sending
        // Step 1: Request upload endpoint
        let req_resp = self
            .http
            .post("https://api-data.line.me/v2/bot/message/content/upload")
            .bearer_auth(&self.access_token)
            .header("Content-Type", "image/png")
            .body(png_data.to_vec())
            .send_authorized()
            .await;

        match req_resp {
            Ok(resp) if resp.status().is_success() => {
                // Upload succeeded — send image via the response content token
                // LINE's audienceMatch upload returns a content provider URL
                // For simplicity, use the originalContentUrl pattern
                let resp_json: serde_json::Value = resp.json().await.unwrap_or_default();
                let content_url = resp_json["contentUrl"].as_str().unwrap_or("");

                if !content_url.is_empty() {
                    // Send as image message with the uploaded URL
                    self.http
                        .post(crate::line::line_api_url("/message/push"))
                        .bearer_auth(&self.access_token)
                        .json(&serde_json::json!({
                            "to": self.user_id,
                            "messages": [{
                                "type": "image",
                                "originalContentUrl": content_url,
                                "previewImageUrl": content_url,
                            }]
                        }))
                        .send_authorized()
                        .await
                        .map_err(|e| ChannelSendError(format!("LINE sendImage: {e}")))?;

                    // Send caption as follow-up text
                    if !caption.is_empty() {
                        self.send_text(caption).await?;
                    }
                    return Ok(());
                }
            }
            _ => {
                // Blob upload not available — fall back to base64 in Flex Message
            }
        }

        // Fallback: Blob upload not available — send text notification
        let msg = format!(
            "{caption}\n(📸 截圖已擷取，共 {} KB — 需設定 LINE Blob Upload API 才能顯示圖片)",
            png_data.len() / 1024
        );
        self.send_text(&msg).await
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        // Send a Confirm Template message via LINE
        let confirm_msg = serde_json::json!({
            "type": "template",
            "altText": prompt,
            "template": {
                "type": "confirm",
                "text": prompt,
                "actions": [
                    {"type": "message", "label": "確認", "text": "確認"},
                    {"type": "message", "label": "取消", "text": "取消"},
                ]
            }
        });

        self.http
            .post(crate::line::line_api_url("/message/push"))
            .bearer_auth(&self.access_token)
            .json(&serde_json::json!({
                "to": self.user_id,
                "messages": [confirm_msg]
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("LINE confirm: {e}")))?;

        if let Some(png) = screenshot {
            self.send_photo(png, "").await?;
        }

        // Wait for the user's reply via the global confirmation channel
        wait_for_confirmation(&self.user_id, timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "line"
    }
}

// ===========================================================================
// 3. Discord
// ===========================================================================

/// Discord channel sender — REST API `Create Message` with file attachment.
pub struct DiscordSender {
    pub(crate) bot_token: String,
    pub(crate) channel_id: String,
    /// The requesting user's Discord ID (for confirmation scoping).
    pub(crate) user_id: String,
    pub(crate) http: reqwest::Client,
}

#[async_trait]
impl ChannelSender for DiscordSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        let url = format!(
            "https://discord.com/api/v10/channels/{}/messages",
            self.channel_id
        );
        #[cfg(test)]
        let url = crate::discord::test_sender_url(&self.bot_token, &url);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bot {}", self.bot_token))
            .json(&serde_json::json!({"content": text}))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Discord send: {e}")))?;
        require_api_success("Discord", resp).await?;
        Ok(())
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        let url = format!(
            "https://discord.com/api/v10/channels/{}/messages",
            self.channel_id
        );
        let file_part = reqwest::multipart::Part::bytes(png_data.to_vec())
            .file_name("screenshot.png")
            .mime_str("image/png")
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let payload = serde_json::json!({"content": caption}).to_string();
        let payload_part = reqwest::multipart::Part::text(payload)
            .mime_str("application/json")
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .part("payload_json", payload_part)
            .part("files[0]", file_part);
        self.http
            .post(&url)
            .header("Authorization", format!("Bot {}", self.bot_token))
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Discord sendPhoto: {e}")))?;
        Ok(())
    }

    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<(), ChannelSendError> {
        let url = format!(
            "https://discord.com/api/v10/channels/{}/messages",
            self.channel_id
        );
        #[cfg(test)]
        let url = crate::discord::test_sender_url(&self.bot_token, &url);
        let file_part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str(mime)
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let payload = serde_json::json!({"content": ""}).to_string();
        let payload_part = reqwest::multipart::Part::text(payload)
            .mime_str("application/json")
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .part("payload_json", payload_part)
            .part("files[0]", file_part);
        self.http
            .post(&url)
            .header("Authorization", format!("Bot {}", self.bot_token))
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Discord sendDocument: {e}")))?;
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        // SEC: Use user_id (not channel_id) to prevent other channel members from approving
        let confirm_key = if self.user_id.is_empty() {
            &self.channel_id
        } else {
            &self.user_id
        };
        wait_for_confirmation(confirm_key, _timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "discord"
    }
}

// ===========================================================================
// 4. Slack
// ===========================================================================

/// Slack channel sender — Web API `chat.postMessage` / `files.uploadV2`.
pub struct SlackSender {
    pub(crate) bot_token: String,
    pub(crate) channel_id: String,
    /// The requesting user's Slack ID (for confirmation scoping).
    pub(crate) user_id: String,
    pub(crate) thread: Option<String>,
    pub(crate) http: reqwest::Client,
}

fn slack_thread_payload(mut payload: serde_json::Value, thread: Option<&str>) -> serde_json::Value {
    if let Some(thread) = thread { payload["thread_ts"] = thread.into(); }
    payload
}

#[async_trait]
impl ChannelSender for SlackSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        let resp = self
            .http
            .post("https://slack.com/api/chat.postMessage")
            .header("Authorization", format!("Bearer {}", self.bot_token))
            .json(&slack_thread_payload(serde_json::json!({
                "channel": self.channel_id,
                "text": text
            }), self.thread.as_deref()))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack postMessage: {e}")))?;
        let body = require_api_success("Slack", resp).await?;
        require_slack_ok(&body)?;
        crate::conversation_ledger::delivery::note_receipts(&text_receipt_ids("slack", &body));
        Ok(())
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        // Slack files.uploadV2: get upload URL → PUT file → complete upload
        // Step 1: Get upload URL
        let get_url_resp = self
            .http
            .post("https://slack.com/api/files.getUploadURLExternal")
            .header("Authorization", format!("Bearer {}", self.bot_token))
            .json(&serde_json::json!({
                "filename": "screenshot.png",
                "length": png_data.len(),
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack getUploadURL: {e}")))?;

        let resp_json: serde_json::Value = get_url_resp
            .json()
            .await
            .map_err(|e| ChannelSendError(format!("Slack getUploadURL parse: {e}")))?;

        let upload_url = resp_json["upload_url"]
            .as_str()
            .ok_or_else(|| ChannelSendError("Slack: no upload_url in response".into()))?;
        let file_id = resp_json["file_id"]
            .as_str()
            .ok_or_else(|| ChannelSendError("Slack: no file_id in response".into()))?;

        // SEC: Validate upload URL domain to prevent SSRF
        if !upload_url.starts_with("https://files.slack.com/") {
            return Err(ChannelSendError(format!(
                "Slack upload URL domain mismatch (possible SSRF): {upload_url}"
            )));
        }

        // Step 2: Upload file
        self.http
            .put(upload_url)
            .body(png_data.to_vec())
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack file upload: {e}")))?;

        // Step 3: Complete upload with channel share
        self.http
            .post("https://slack.com/api/files.completeUploadExternal")
            .header("Authorization", format!("Bearer {}", self.bot_token))
            .json(&slack_thread_payload(serde_json::json!({
                "files": [{"id": file_id, "title": caption}],
                "channel_id": self.channel_id,
                "initial_comment": caption,
            }), self.thread.as_deref()))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack completeUpload: {e}")))?;

        Ok(())
    }

    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        _mime: &str,
    ) -> Result<(), ChannelSendError> {
        // Slack files.uploadV2: getUploadURLExternal → PUT bytes → completeUploadExternal.
        let get_url_resp = self
            .http
            .post("https://slack.com/api/files.getUploadURLExternal")
            .header("Authorization", format!("Bearer {}", self.bot_token))
            .json(&serde_json::json!({ "filename": filename, "length": data.len() }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack getUploadURL: {e}")))?;
        let resp_json: serde_json::Value = get_url_resp
            .json()
            .await
            .map_err(|e| ChannelSendError(format!("Slack getUploadURL parse: {e}")))?;
        let upload_url = resp_json["upload_url"]
            .as_str()
            .ok_or_else(|| ChannelSendError("Slack: no upload_url in response".into()))?;
        let file_id = resp_json["file_id"]
            .as_str()
            .ok_or_else(|| ChannelSendError("Slack: no file_id in response".into()))?;
        // SEC: validate upload URL domain to prevent SSRF.
        if !upload_url.starts_with("https://files.slack.com/") {
            return Err(ChannelSendError(format!(
                "Slack upload URL domain mismatch (possible SSRF): {upload_url}"
            )));
        }
        self.http
            .put(upload_url)
            .body(data.to_vec())
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack file upload: {e}")))?;
        self.http
            .post("https://slack.com/api/files.completeUploadExternal")
            .header("Authorization", format!("Bearer {}", self.bot_token))
            .json(&slack_thread_payload(serde_json::json!({
                "files": [{"id": file_id, "title": filename}],
                "channel_id": self.channel_id,
            }), self.thread.as_deref()))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Slack completeUpload: {e}")))?;
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        // SEC: Use user_id when available to prevent other channel members from approving
        let confirm_key = if self.user_id.is_empty() {
            &self.channel_id
        } else {
            &self.user_id
        };
        wait_for_confirmation(confirm_key, _timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "slack"
    }
}

// ===========================================================================
// 5. WhatsApp
// ===========================================================================

/// WhatsApp channel sender — Cloud API (Meta Business Platform).
pub struct WhatsAppSender {
    pub(crate) access_token: String,
    pub(crate) phone_number_id: String,
    pub(crate) to: String,
    pub(crate) http: reqwest::Client,
}

#[async_trait]
impl ChannelSender for WhatsAppSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        self.send_text_receipt(text, "notify", "").await.map(|_| ())
    }

    async fn send_text_receipt(&self, text: &str, _kind: &str, _ref_id: &str) -> Result<Vec<String>, ChannelSendError> {
        let url = format!(
            "https://graph.facebook.com/v20.0/{}/messages",
            self.phone_number_id
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.access_token)
            .json(&serde_json::json!({
                "messaging_product": "whatsapp",
                "to": self.to,
                "type": "text",
                "text": {"body": text}
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp send: {e}")))?;
        let body = require_api_success("WhatsApp", resp).await?;
        let ids: Vec<String> = text_receipt_ids("whatsapp", &body).into_iter().map(|id|
            crate::conversation_ledger::quote::account_message_id("whatsapp", &self.phone_number_id, &id)).collect();
        crate::conversation_ledger::delivery::note_receipts(&ids);
        Ok(ids)
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        // Step 1: Upload media to WhatsApp
        let upload_url = format!(
            "https://graph.facebook.com/v20.0/{}/media",
            self.phone_number_id
        );
        let file_part = reqwest::multipart::Part::bytes(png_data.to_vec())
            .file_name("screenshot.png")
            .mime_str("image/png")
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("messaging_product", "whatsapp")
            .text("type", "image/png")
            .part("file", file_part);

        let upload_resp = self
            .http
            .post(&upload_url)
            .bearer_auth(&self.access_token)
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp media upload: {e}")))?;

        let resp_json: serde_json::Value = upload_resp
            .json()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp upload parse: {e}")))?;

        let media_id = resp_json["id"]
            .as_str()
            .ok_or_else(|| ChannelSendError("WhatsApp: no media id".into()))?;

        // Step 2: Send image message with media_id
        let msg_url = format!(
            "https://graph.facebook.com/v20.0/{}/messages",
            self.phone_number_id
        );
        self.http
            .post(&msg_url)
            .bearer_auth(&self.access_token)
            .json(&serde_json::json!({
                "messaging_product": "whatsapp",
                "to": self.to,
                "type": "image",
                "image": {
                    "id": media_id,
                    "caption": caption,
                }
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp sendImage: {e}")))?;

        Ok(())
    }

    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<(), ChannelSendError> {
        // Step 1: upload media (type = actual document MIME).
        let upload_url = format!(
            "https://graph.facebook.com/v20.0/{}/media",
            self.phone_number_id
        );
        let file_part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str(mime)
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("messaging_product", "whatsapp")
            .text("type", mime.to_string())
            .part("file", file_part);
        let upload_resp = self
            .http
            .post(&upload_url)
            .bearer_auth(&self.access_token)
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp media upload: {e}")))?;
        let resp_json: serde_json::Value = upload_resp
            .json()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp upload parse: {e}")))?;
        let media_id = resp_json["id"]
            .as_str()
            .ok_or_else(|| ChannelSendError("WhatsApp: no media id".into()))?;
        // Step 2: send document message.
        let msg_url = format!(
            "https://graph.facebook.com/v20.0/{}/messages",
            self.phone_number_id
        );
        self.http
            .post(&msg_url)
            .bearer_auth(&self.access_token)
            .json(&serde_json::json!({
                "messaging_product": "whatsapp",
                "to": self.to,
                "type": "document",
                "document": { "id": media_id, "filename": filename }
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("WhatsApp sendDocument: {e}")))?;
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        wait_for_confirmation(&self.to, _timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "whatsapp"
    }
}

// ===========================================================================
// 6. Feishu (Lark)
// ===========================================================================

/// Feishu channel sender — Open API `im/v1/messages`.
pub struct FeishuSender {
    pub(crate) home_dir: std::path::PathBuf,
    pub(crate) access_token: String,
    pub(crate) chat_id: String,
    pub(crate) http: reqwest::Client,
}

#[async_trait]
impl ChannelSender for FeishuSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        crate::product_policy::require_channel(&self.home_dir, "feishu").map_err(ChannelSendError)?;
        let resp = self
            .http
            .post("https://open.feishu.cn/open-apis/im/v1/messages")
            .bearer_auth(&self.access_token)
            .query(&[("receive_id_type", "chat_id")])
            .json(&serde_json::json!({
                "receive_id": self.chat_id,
                "msg_type": "text",
                "content": serde_json::json!({"text": text}).to_string(),
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Feishu send: {e}")))?;
        let body = require_api_success("Feishu", resp).await?;
        require_feishu_code_zero(&body)?;
        crate::conversation_ledger::delivery::note_receipts(&text_receipt_ids("feishu", &body));
        Ok(())
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        crate::product_policy::require_channel(&self.home_dir, "feishu").map_err(ChannelSendError)?;
        // Step 1: Upload image to Feishu
        let file_part = reqwest::multipart::Part::bytes(png_data.to_vec())
            .file_name("screenshot.png")
            .mime_str("image/png")
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("image_type", "message")
            .part("image", file_part);

        let upload_resp = self
            .http
            .post("https://open.feishu.cn/open-apis/im/v1/images")
            .bearer_auth(&self.access_token)
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Feishu image upload: {e}")))?;

        let resp_json: serde_json::Value = upload_resp
            .json()
            .await
            .map_err(|e| ChannelSendError(format!("Feishu upload parse: {e}")))?;

        let image_key = resp_json["data"]["image_key"]
            .as_str()
            .ok_or_else(|| ChannelSendError("Feishu: no image_key".into()))?;

        // Step 2: Send image message
        self.http
            .post("https://open.feishu.cn/open-apis/im/v1/messages")
            .bearer_auth(&self.access_token)
            .query(&[("receive_id_type", "chat_id")])
            .json(&serde_json::json!({
                "receive_id": self.chat_id,
                "msg_type": "image",
                "content": serde_json::json!({"image_key": image_key}).to_string(),
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Feishu sendImage: {e}")))?;

        // Send caption as follow-up text
        if !caption.is_empty() {
            self.send_text(caption).await?;
        }

        Ok(())
    }

    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        _mime: &str,
    ) -> Result<(), ChannelSendError> {
        crate::product_policy::require_channel(&self.home_dir, "feishu").map_err(ChannelSendError)?;
        // Step 1: upload file (Feishu file_type — map the well-known ones, else
        // "stream" for a generic binary). Office docs use their native types.
        let file_type = match filename
            .rsplit('.')
            .next()
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("pdf") => "pdf",
            Some("doc") | Some("docx") => "doc",
            Some("xls") | Some("xlsx") => "xls",
            Some("ppt") | Some("pptx") => "ppt",
            Some("mp4") => "mp4",
            _ => "stream",
        };
        let file_part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str(_mime)
            .map_err(|e| ChannelSendError(e.to_string()))?;
        let form = reqwest::multipart::Form::new()
            .text("file_type", file_type)
            .text("file_name", filename.to_string())
            .part("file", file_part);
        let upload_url = "https://open.feishu.cn/open-apis/im/v1/files";
        #[cfg(test)]
        let upload_url = crate::test_channel_provider::url(&self.access_token, upload_url);
        let upload_resp = self
            .http
            .post(upload_url)
            .bearer_auth(&self.access_token)
            .multipart(form)
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Feishu file upload: {e}")))?;
        let resp_json = require_feishu_document_receipt("Feishu file upload", upload_resp).await?;
        let file_key = resp_json["data"]["file_key"]
            .as_str()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| ChannelSendError("Feishu: no file_key".into()))?;
        // Step 2: send file message.
        let message_url = "https://open.feishu.cn/open-apis/im/v1/messages";
        #[cfg(test)]
        let message_url = crate::test_channel_provider::url(&self.access_token, message_url);
        let sent = self.http
            .post(message_url)
            .bearer_auth(&self.access_token)
            .query(&[("receive_id_type", "chat_id")])
            .json(&serde_json::json!({
                "receive_id": self.chat_id,
                "msg_type": "file",
                "content": serde_json::json!({"file_key": file_key}).to_string(),
            }))
            .send_authorized()
            .await
            .map_err(|e| ChannelSendError(format!("Feishu sendFile: {e}")))?;
        require_feishu_document_receipt("Feishu file message", sent).await?;
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        wait_for_confirmation(&self.chat_id, _timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "feishu"
    }
}

// ===========================================================================
// 7. Google Chat
// ===========================================================================

#[path = "channel_sender_googlechat_files.rs"]
pub(crate) mod googlechat_files;

/// Google Chat sender — REST `spaces.messages.create` with service-account
/// auth (credentials read from global config; the space must already
/// contain the Chat app).
pub struct GoogleChatSender {
    pub(crate) home_dir: std::path::PathBuf,
    /// Space resource name (`spaces/AAAA…`).
    pub(crate) space: String,
    pub(crate) thread: Option<String>,
    /// Existing turn credentials let a settings-read failure still send a notice.
    pub(crate) file_creds: Option<std::sync::Arc<crate::googlechat::GoogleChatCreds>>,
    /// Requesting user's Chat id (`users/…`) for confirmation scoping.
    pub(crate) user_id: String,
    /// The AI employee whose own Chat app sends (falls back to the shared
    /// app when that employee has none). `None` = shared app.
    pub(crate) agent: Option<String>,
    /// Actual answering employee for file delivery/audit, independent of app identity.
    pub(crate) delivery_agent: Option<String>,
}

/// Create a Google Chat sender (dedicated constructor — needs `home_dir`
/// for service-account credentials, which `ChannelTarget` doesn't carry).
pub fn create_googlechat_sender(
    home_dir: std::path::PathBuf,
    space: String,
    user_id: String,
) -> Box<dyn ChannelSender> {
    create_googlechat_sender_for(home_dir, space, user_id, None)
}

/// [`create_googlechat_sender`] sending as `agent`'s own Chat app.
pub fn create_googlechat_sender_for(
    home_dir: std::path::PathBuf,
    space: String,
    user_id: String,
    agent: Option<String>,
) -> Box<dyn ChannelSender> {
    Box::new(GoogleChatSender {
        home_dir,
        space,
        thread: None,
        file_creds: None,
        user_id,
        delivery_agent: agent.clone(),
        agent,
    })
}

/// Keep notice filenames independent of the host path syntax and chat markup.
pub(crate) fn delivery_filename(filename: &str) -> String {
    let leaf = filename.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or("");
    let cleaned: String = leaf.chars().filter(|c| {
        !c.is_control() && !matches!(c,
            '<' | '>' | '`' | '&' | '*' | '~' | '[' | ']' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }).take(200).collect();
    let cleaned = cleaned.trim();
    if matches!(cleaned, "" | "." | "..") { "document".to_owned() } else { cleaned.to_owned() }
}

pub(crate) enum DeliveryNotice {
    Unsupported { kb: usize, archived: bool },
    DriveDisabled,
    Failed { archived: bool },
}

pub(crate) fn delivery_notice(home: Option<&Path>, filename: &str, notice: DeliveryNotice) -> String {
    use crate::trigger_route::texts::{Lang, lang_for};
    let lang = home.map_or(Lang::ZhTw, lang_for);
    let name = delivery_filename(filename);
    match (notice, lang) {
        (DeliveryNotice::Unsupported { kb, archived: true }, Lang::En) => format!(
            "\u{1f4ce} File \"{name}\" (~{kb} KB) is ready. This channel does not support direct file transfers. Please download it from the web Files page or use a channel that supports file delivery."
        ),
        (DeliveryNotice::Unsupported { kb, archived: true }, Lang::ZhTw) => format!(
            "\u{1f4ce} \u{5df2}\u{7522}\u{751f}\u{6a94}\u{6848}\u{300c}{name}\u{300d}\u{ff08}\u{7d04} {kb} KB\u{ff09}\u{3002}\u{6b64}\u{901a}\u{9053}\u{4e0d}\u{652f}\u{63f4}\u{76f4}\u{63a5}\u{50b3}\u{9001}\u{6a94}\u{6848}\u{ff0c}\u{8acb}\u{81f3}\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}\u{4e0b}\u{8f09}\u{ff0c}\u{6216}\u{6539}\u{7528}\u{652f}\u{63f4}\u{50b3}\u{6a94}\u{7684}\u{901a}\u{9053}\u{3002}"
        ),
        (DeliveryNotice::Unsupported { kb, archived: true }, Lang::Ja) => format!(
            "\u{1f4ce} \u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{300c}{name}\u{300d}\u{ff08}\u{7d04} {kb} KB\u{ff09}\u{3092}\u{4f5c}\u{6210}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}\u{3053}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{306f}\u{76f4}\u{63a5}\u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{9001}\u{4fe1}\u{306b}\u{5bfe}\u{5fdc}\u{3057}\u{3066}\u{3044}\u{307e}\u{305b}\u{3093}\u{3002}Web \u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{753b}\u{9762}\u{304b}\u{3089}\u{30c0}\u{30a6}\u{30f3}\u{30ed}\u{30fc}\u{30c9}\u{3059}\u{308b}\u{304b}\u{3001}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{9001}\u{4fe1}\u{5bfe}\u{5fdc}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{3092}\u{3054}\u{5229}\u{7528}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
        ),
        (DeliveryNotice::Unsupported { kb, archived: false }, Lang::En) => format!(
            "\u{1f4ce} File \"{name}\" (~{kb} KB) is ready. This channel does not support direct file transfers. Please use a channel that supports file delivery."
        ),
        (DeliveryNotice::Unsupported { kb, archived: false }, Lang::ZhTw) => format!(
            "\u{1f4ce} \u{5df2}\u{7522}\u{751f}\u{6a94}\u{6848}\u{300c}{name}\u{300d}\u{ff08}\u{7d04} {kb} KB\u{ff09}\u{3002}\u{6b64}\u{901a}\u{9053}\u{4e0d}\u{652f}\u{63f4}\u{76f4}\u{63a5}\u{50b3}\u{9001}\u{6a94}\u{6848}\u{ff0c}\u{8acb}\u{6539}\u{7528}\u{652f}\u{63f4}\u{50b3}\u{6a94}\u{7684}\u{901a}\u{9053}\u{3002}"
        ),
        (DeliveryNotice::Unsupported { kb, archived: false }, Lang::Ja) => format!(
            "\u{1f4ce} \u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{300c}{name}\u{300d}\u{ff08}\u{7d04} {kb} KB\u{ff09}\u{3092}\u{4f5c}\u{6210}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}\u{3053}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{306f}\u{76f4}\u{63a5}\u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{9001}\u{4fe1}\u{306b}\u{5bfe}\u{5fdc}\u{3057}\u{3066}\u{3044}\u{307e}\u{305b}\u{3093}\u{3002}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{9001}\u{4fe1}\u{5bfe}\u{5fdc}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{3092}\u{3054}\u{5229}\u{7528}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
        ),
        (DeliveryNotice::DriveDisabled, Lang::En) => format!(
            "\u{1f4ce} File \"{name}\" is ready. Google Drive link delivery is not enabled for this channel. Please download it from the web Files page or use a channel that supports file delivery."
        ),
        (DeliveryNotice::DriveDisabled, Lang::ZhTw) => format!(
            "\u{1f4ce} \u{5df2}\u{7522}\u{751f}\u{6a94}\u{6848}\u{300c}{name}\u{300d}\u{3002}\u{6b64}\u{901a}\u{9053}\u{76ee}\u{524d}\u{672a}\u{555f}\u{7528}\u{96f2}\u{7aef}\u{786c}\u{789f}\u{9023}\u{7d50}\u{4ea4}\u{4ed8}\u{ff0c}\u{8acb}\u{81f3}\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}\u{4e0b}\u{8f09}\u{ff0c}\u{6216}\u{6539}\u{7528}\u{652f}\u{63f4}\u{50b3}\u{6a94}\u{7684}\u{901a}\u{9053}\u{3002}"
        ),
        (DeliveryNotice::DriveDisabled, Lang::Ja) => format!(
            "\u{1f4ce} \u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{300c}{name}\u{300d}\u{3092}\u{4f5c}\u{6210}\u{3057}\u{307e}\u{3057}\u{305f}\u{3002}\u{3053}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{3067}\u{306f} Google \u{30c9}\u{30e9}\u{30a4}\u{30d6}\u{30ea}\u{30f3}\u{30af}\u{914d}\u{4fe1}\u{304c}\u{6709}\u{52b9}\u{306b}\u{306a}\u{3063}\u{3066}\u{3044}\u{307e}\u{305b}\u{3093}\u{3002}Web \u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{753b}\u{9762}\u{304b}\u{3089}\u{30c0}\u{30a6}\u{30f3}\u{30ed}\u{30fc}\u{30c9}\u{3059}\u{308b}\u{304b}\u{3001}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{9001}\u{4fe1}\u{5bfe}\u{5fdc}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{3092}\u{3054}\u{5229}\u{7528}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
        ),
        (DeliveryNotice::Failed { archived: true }, Lang::En) => format!(
            "\u{26a0}\u{fe0f} File \"{name}\" could not be sent in this channel. It has been saved in the system\u{2014}please download it from the web Files page or try again later."
        ),
        (DeliveryNotice::Failed { archived: true }, Lang::ZhTw) => format!(
            "\u{26a0}\u{fe0f} \u{6a94}\u{6848}\u{300c}{name}\u{300d}\u{7121}\u{6cd5}\u{900f}\u{904e}\u{6b64}\u{901a}\u{9053}\u{9001}\u{51fa}\u{ff0c}\u{5df2}\u{4fdd}\u{7559}\u{65bc}\u{7cfb}\u{7d71}\u{4e2d}\u{ff0c}\u{8acb}\u{81f3}\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}\u{4e0b}\u{8f09}\u{6216}\u{7a0d}\u{5f8c}\u{91cd}\u{8a66}\u{3002}"
        ),
        (DeliveryNotice::Failed { archived: true }, Lang::Ja) => format!(
            "\u{26a0}\u{fe0f} \u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{300c}{name}\u{300d}\u{306f}\u{3053}\u{306e}\u{30c1}\u{30e3}\u{30cd}\u{30eb}\u{3067}\u{9001}\u{4fe1}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\u{3002}\u{30b7}\u{30b9}\u{30c6}\u{30e0}\u{306b}\u{4fdd}\u{5b58}\u{3055}\u{308c}\u{3066}\u{3044}\u{308b}\u{305f}\u{3081}\u{3001}Web \u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{753b}\u{9762}\u{304b}\u{3089}\u{30c0}\u{30a6}\u{30f3}\u{30ed}\u{30fc}\u{30c9}\u{3059}\u{308b}\u{304b}\u{3001}\u{6642}\u{9593}\u{3092}\u{304a}\u{3044}\u{3066}\u{518d}\u{8a66}\u{884c}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
        ),
        (DeliveryNotice::Failed { archived: false }, Lang::En) => format!(
            "\u{26a0}\u{fe0f} File \"{name}\" could not be delivered here. Please regenerate the file or try again later."
        ),
        (DeliveryNotice::Failed { archived: false }, Lang::ZhTw) => format!(
            "\u{26a0}\u{fe0f} \u{6a94}\u{6848}\u{300c}{name}\u{300d}\u{7121}\u{6cd5}\u{5728}\u{6b64}\u{4ea4}\u{4ed8}\u{ff0c}\u{8acb}\u{91cd}\u{65b0}\u{7522}\u{751f}\u{6a94}\u{6848}\u{6216}\u{7a0d}\u{5f8c}\u{91cd}\u{8a66}\u{3002}"
        ),
        (DeliveryNotice::Failed { archived: false }, Lang::Ja) => format!(
            "\u{26a0}\u{fe0f} \u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{300c}{name}\u{300d}\u{306f}\u{3053}\u{3053}\u{3067}\u{306f}\u{9001}\u{4fe1}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\u{3002}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{3092}\u{518d}\u{4f5c}\u{6210}\u{3059}\u{308b}\u{304b}\u{3001}\u{6642}\u{9593}\u{3092}\u{304a}\u{3044}\u{3066}\u{518d}\u{8a66}\u{884c}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"
        ),
    }
}

#[async_trait]
impl ChannelSender for GoogleChatSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        crate::googlechat::send_text_to_space_as(&self.home_dir, self.agent.as_deref(), &self.space, text)
            .await
            .map_err(|e| ChannelSendError(e.user_message(&self.home_dir)))
    }

    async fn send_text_receipt(&self, text: &str, _kind: &str, _ref_id: &str) -> Result<Vec<String>, ChannelSendError> {
        crate::googlechat::send_text_to_space_receipt_as(&self.home_dir, self.agent.as_deref(), &self.space, text)
            .await.map_err(|e| ChannelSendError(e.user_message(&self.home_dir)))
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        googlechat_files::send(self, png_data, "image.png", "image/png", caption, false).await
    }

    async fn send_document(&self, data: &[u8], filename: &str, mime: &str) -> Result<(), ChannelSendError> {
        self.send_document_with_archive(data, filename, mime, false).await
    }

    async fn send_document_with_archive(
        &self, data: &[u8], filename: &str, mime: &str, archived: bool,
    ) -> Result<(), ChannelSendError> {
        googlechat_files::send(self, data, filename, mime, "", archived).await
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        let key = if self.user_id.is_empty() {
            &self.space
        } else {
            &self.user_id
        };
        wait_for_confirmation(key, timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "googlechat"
    }
}

// ===========================================================================
// 8. Microsoft Teams
// ===========================================================================

/// Teams sender — Bot Connector proactive send into a previously-seen
/// conversation (uses the persisted conversation reference for serviceUrl).
pub struct TeamsSender {
    pub(crate) home_dir: std::path::PathBuf,
    pub(crate) conversation_id: String,
    /// Requesting user's Teams id (`29:…`) for confirmation scoping.
    pub(crate) user_id: String,
}

/// Create a Teams sender (dedicated constructor — needs `home_dir` for
/// app credentials + the conversation reference store).
pub fn create_teams_sender(
    home_dir: std::path::PathBuf,
    conversation_id: String,
    user_id: String,
) -> Box<dyn ChannelSender> {
    Box::new(TeamsSender {
        home_dir,
        conversation_id,
        user_id,
    })
}

#[async_trait]
impl ChannelSender for TeamsSender {
    fn home_dir(&self) -> Option<&Path> {
        Some(&self.home_dir)
    }

    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        crate::msteams::send_text_to_conversation(&self.home_dir, &self.conversation_id, text)
            .await
            .map_err(ChannelSendError)
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        crate::channel_capabilities::log_unsupported(
            self.channel_type(),
            crate::channel_capabilities::Capability::PhotoUpload,
            "send_photo: no native image-upload API, degrading to text notice",
        );
        let msg = format!(
            "{caption}\n(📸 截圖已擷取，共 {} KB — Teams 圖片附件上傳尚未支援)",
            png_data.len() / 1024
        );
        self.send_text(&msg).await
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        let key = if self.user_id.is_empty() {
            &self.conversation_id
        } else {
            &self.user_id
        };
        wait_for_confirmation(key, timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "teams"
    }
}

// ===========================================================================
// 9. WeCom (企業微信)
// ===========================================================================

/// WeCom sender — self-built app `message/send` (text) + `media/upload`
/// (image). Credentials (corpid / corpsecret / agentid) are read from
/// global config, so this needs `home_dir` like Teams / Google Chat.
pub struct WeComSender {
    pub(crate) home_dir: std::path::PathBuf,
    /// Target member UserID (`touser`).
    pub(crate) touser: String,
}

/// Create a WeCom sender (dedicated constructor — needs `home_dir` for
/// corp credentials, which `ChannelTarget` doesn't carry).
pub fn create_wecom_sender(home_dir: std::path::PathBuf, touser: String) -> Box<dyn ChannelSender> {
    Box::new(WeComSender { home_dir, touser })
}

#[async_trait]
impl ChannelSender for WeComSender {
    fn home_dir(&self) -> Option<&Path> {
        Some(&self.home_dir)
    }

    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        crate::wecom::send_text_via_config(&self.home_dir, &self.touser, text)
            .await
            .map_err(ChannelSendError)
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        crate::wecom::send_photo_via_config(&self.home_dir, &self.touser, png_data)
            .await
            .map_err(ChannelSendError)?;
        if !caption.is_empty() {
            self.send_text(caption).await?;
        }
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        wait_for_confirmation(&self.touser, timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "wecom"
    }
}

// ===========================================================================
// 10. DingTalk (釘釘)
// ===========================================================================

/// DingTalk sender — enterprise internal robot reply via the persisted
/// per-conversation `sessionWebhook` (valid ~90 min after the last inbound
/// message; sends past expiry fail with a clear error).
pub struct DingTalkSender {
    pub(crate) home_dir: std::path::PathBuf,
    pub(crate) conversation_id: String,
    /// Requesting user's staff id for confirmation scoping.
    pub(crate) user_id: String,
}

/// Create a DingTalk sender (dedicated constructor — needs `home_dir` for
/// the session-webhook store, which `ChannelTarget` doesn't carry).
pub fn create_dingtalk_sender(
    home_dir: std::path::PathBuf,
    conversation_id: String,
    user_id: String,
) -> Box<dyn ChannelSender> {
    Box::new(DingTalkSender {
        home_dir,
        conversation_id,
        user_id,
    })
}

#[async_trait]
impl ChannelSender for DingTalkSender {
    fn home_dir(&self) -> Option<&Path> {
        Some(&self.home_dir)
    }

    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        crate::dingtalk::send_text_to_conversation(&self.home_dir, &self.conversation_id, text)
            .await
            .map_err(ChannelSendError)
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        // sessionWebhook has no binary upload; deliver the caption + a size
        // note (fail-soft, consistent with Google Chat / Teams fallback).
        crate::channel_capabilities::log_unsupported(
            self.channel_type(),
            crate::channel_capabilities::Capability::PhotoUpload,
            "send_photo: sessionWebhook has no binary upload, degrading to text notice",
        );
        let msg = format!(
            "{caption}\n(📸 截圖已擷取，共 {} KB — 釘釘圖片附件上傳尚未支援)",
            png_data.len() / 1024
        );
        self.send_text(&msg).await
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        let key = if self.user_id.is_empty() {
            &self.conversation_id
        } else {
            &self.user_id
        };
        wait_for_confirmation(key, timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "dingtalk"
    }
}

// ===========================================================================
// 11. WebChat (WebSocket)
// ===========================================================================

/// WebChat sender — sends JSON messages over the WebSocket broadcast channel.
///
/// Uses the gateway's `event_tx` broadcast sender to push messages to the
/// connected WebSocket client.
///
/// Use `create_webchat_sender()` (not the generic `create_sender()`) to get
/// a fully functional instance with the broadcast channel attached.
pub struct WebChatSender {
    pub(crate) session_id: String,
    /// Broadcast sender — must be provided for messages to be delivered.
    pub(crate) event_tx: Option<tokio::sync::broadcast::Sender<String>>,
}

/// Create a WebChat sender with the broadcast channel attached.
///
/// This is the preferred way to create a WebChat sender. The generic
/// `create_sender()` factory cannot pass the broadcast tx.
pub fn create_webchat_sender(
    session_id: String,
    event_tx: tokio::sync::broadcast::Sender<String>,
) -> Box<dyn ChannelSender> {
    Box::new(WebChatSender {
        session_id,
        event_tx: Some(event_tx),
    })
}

#[async_trait]
impl ChannelSender for WebChatSender {
    async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
        let msg = serde_json::json!({
            "type": "computer_use_text",
            "session_id": self.session_id,
            "text": text,
        });
        if let Some(ref tx) = self.event_tx {
            tx.send(msg.to_string()).ok();
        }
        Ok(())
    }

    async fn send_photo(&self, png_data: &[u8], caption: &str) -> Result<(), ChannelSendError> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(png_data);
        let msg = serde_json::json!({
            "type": "computer_use_photo",
            "session_id": self.session_id,
            "image_base64": b64,
            "caption": caption,
        });
        if let Some(ref tx) = self.event_tx {
            tx.send(msg.to_string()).ok();
        }
        Ok(())
    }

    async fn send_document(
        &self,
        data: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<(), ChannelSendError> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let msg = serde_json::json!({
            "type": "document",
            "session_id": self.session_id,
            "filename": filename,
            "mime": mime,
            "data_base64": b64,
        });
        if let Some(ref tx) = self.event_tx {
            tx.send(msg.to_string()).ok();
        }
        Ok(())
    }

    async fn request_confirmation(
        &self,
        prompt: &str,
        screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        if let Some(png) = screenshot {
            self.send_photo(png, prompt).await?;
        } else {
            self.send_text(prompt).await?;
        }
        wait_for_confirmation(&self.session_id, _timeout_secs).await
    }

    fn channel_type(&self) -> &'static str {
        "webchat"
    }
}

// ===========================================================================
// Null sender (testing / fallback)
// ===========================================================================

/// No-op sender for non-channel contexts.
///
/// SECURITY: `request_confirmation` returns `false` (deny-by-default) to prevent
/// high-risk operations from being silently auto-approved when no real channel
/// is connected.
pub struct NullSender;

#[async_trait]
impl ChannelSender for NullSender {
    async fn send_text(&self, _text: &str) -> Result<(), ChannelSendError> {
        Ok(())
    }
    async fn send_photo(&self, _png_data: &[u8], _caption: &str) -> Result<(), ChannelSendError> {
        Ok(())
    }
    async fn request_confirmation(
        &self,
        _prompt: &str,
        _screenshot: Option<&[u8]>,
        _timeout_secs: u64,
    ) -> Result<bool, ChannelSendError> {
        // Deny-by-default: no real channel means no one to confirm
        Ok(false)
    }
    fn channel_type(&self) -> &'static str {
        "null"
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    include!("channel_sender_googlechat_tests.rs");

    #[tokio::test]
    async fn null_sender_deny_by_default() {
        let sender = NullSender;
        assert!(sender.send_text("hello").await.is_ok());
        assert!(sender.send_photo(b"png", "cap").await.is_ok());
        // NullSender denies confirmations by default (security: no channel = no approval)
        assert!(!sender.request_confirmation("ok?", None, 60).await.unwrap());
        assert_eq!(sender.channel_type(), "null");
    }

    /// A channel with no `send_document` override falls back to a text notice
    /// (not a silent drop). Uses a sender that records send_text calls.
    struct TextOnlySender {
        home: Option<std::path::PathBuf>,
        channel: &'static str,
        seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl ChannelSender for TextOnlySender {
        fn home_dir(&self) -> Option<&Path> { self.home.as_deref() }

        async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
            self.seen.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn send_photo(&self, _png: &[u8], _cap: &str) -> Result<(), ChannelSendError> {
            Ok(())
        }
        async fn request_confirmation(
            &self,
            _p: &str,
            _s: Option<&[u8]>,
            _t: u64,
        ) -> Result<bool, ChannelSendError> {
            Ok(false)
        }
        fn channel_type(&self) -> &'static str {
            self.channel
        }
    }

    #[tokio::test]
    async fn send_document_default_falls_back_to_text() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sender = TextOnlySender { home: None, channel: "textonly", seen: seen.clone() };
        sender
            .send_document(&vec![0u8; 2048], "report.docx", "application/octet-stream")
            .await
            .unwrap();
        let msgs = seen.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].contains("report.docx"), "{}", msgs[0]);
        assert!(msgs[0].contains("2 KB"), "{}", msgs[0]);
    }

    #[tokio::test]
    async fn rm263_text_only_notices_follow_language_archive_and_safe_filename() {
        let home = tempfile::tempdir().unwrap();
        for (locale, files) in [
            ("en", "web Files page"),
            ("zh-TW", "\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}"),
            ("ja-JP", "Web \u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{753b}\u{9762}"),
        ] {
            std::fs::write(home.path().join("config.toml"), format!("[general]\ndefault_language = {locale:?}")).unwrap();
            for channel in ["line", "teams", "wecom", "dingtalk"] {
                let sender = TextOnlySender {
                    home: Some(home.path().to_path_buf()),
                    channel,
                    seen: Default::default(),
                };
                for archived in [true, false] {
                    sender.send_document_with_archive(
                        b"fixture", "C:\\private/rep\t<scr`ipt>ort.docx", "application/octet-stream", archived,
                    ).await.unwrap();
                    let notes = sender.seen.lock().unwrap();
                    let notice = notes.last().unwrap();
                    assert!(notice.contains("repscriptort.docx"), "{notice}");
                    assert_eq!(notice.contains(files), archived, "{notice}");
                    for unsafe_part in ["private", "<", ">", "`", "\t", "\u{8acb}\u{5411}\u{7ba1}\u{7406}\u{54e1}\u{7d22}\u{53d6}"] {
                        assert!(!notice.contains(unsafe_part), "{notice}");
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn fallback_filename_never_includes_host_directories() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sender = TextOnlySender { home: None, channel: "textonly", seen: seen.clone() };
        for filename in ["/private/operator/報告.pdf", r"C:\Users\operator\報告.pdf"] {
            sender.send_document(b"data", filename, "application/pdf").await.unwrap();
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join("config.toml"), "[channels]\ngooglechat_file_delivery = 'notice'\n").unwrap();
            let io = FakeFileIo::default();
            googlechat_files::deliver(home.path(), None, "spaces/A", &io, b"data", filename, "application/pdf", "", false).await.unwrap();
            let notes = io.messages.lock().unwrap();
            let note = &notes[0];
            assert!(note.contains("「報告.pdf」"));
            assert!(!note.contains("operator"));
            assert!(!note.contains("\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}\u{4e0b}\u{8f09}"));
            assert!(note.contains("\u{91cd}\u{65b0}\u{7522}\u{751f}\u{6a94}\u{6848}"));
        }
        for note in seen.lock().unwrap().iter() {
            assert!(note.contains("報告.pdf"));
            assert!(!note.contains("operator"));
        }
    }

    #[test]
    fn factory_creates_telegram() {
        let target = ChannelTarget {
            channel_type: "telegram".into(),
            chat_id: "123".into(),
            token: "bot-token".into(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "telegram");
    }

    #[test]
    fn factory_creates_slack() {
        let target = ChannelTarget {
            channel_type: "slack".into(),
            chat_id: "C123".into(),
            // Split so no contiguous vendor-shaped literal sits in the source.
            token: ["xoxb", "-token"].concat(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "slack");
    }

    #[test]
    fn factory_creates_whatsapp() {
        let target = ChannelTarget {
            channel_type: "whatsapp".into(),
            chat_id: "+886912345678".into(),
            token: "wa-token".into(),
            extra_id: Some("phone_number_id_123".into()),
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "whatsapp");
    }

    #[test]
    fn factory_creates_feishu() {
        let target = ChannelTarget {
            channel_type: "feishu".into(),
            chat_id: "oc_xxx".into(),
            token: "t-xxx".into(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "feishu");
    }

    /// HIGH-B regression: wecom/dingtalk previously fell through the wildcard
    /// to NullSender, so cron / OTP / computer-use sends were silently dropped.
    #[test]
    fn factory_creates_wecom() {
        let target = ChannelTarget {
            channel_type: "wecom".into(),
            chat_id: "zhangsan".into(),
            token: String::new(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "wecom");
    }

    #[test]
    fn factory_creates_dingtalk() {
        let target = ChannelTarget {
            channel_type: "dingtalk".into(),
            chat_id: "cid6906".into(),
            token: String::new(),
            extra_id: Some("manager123".into()),
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "dingtalk");
    }

    /// The confirmed-silent-drop regression: `create_sender` previously had
    /// no arm for "googlechat" at all, so any caller passing a plain
    /// `ChannelTarget` (cron notifications, OTP, computer-use) fell through
    /// to the `_` wildcard and got a `NullSender` — whose `send_text`
    /// always returns `Ok(())`, so a message that was never sent looked
    /// identical to a successful send. Must now return the real
    /// `GoogleChatSender`, never `NullSender`.
    #[test]
    fn factory_creates_googlechat_not_null() {
        let target = ChannelTarget {
            channel_type: "googlechat".into(),
            chat_id: "spaces/AAAA".into(),
            token: String::new(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "googlechat");
        assert_ne!(sender.channel_type(), "null");
    }

    /// Same regression, Teams arm.
    #[test]
    fn factory_creates_teams_not_null() {
        let target = ChannelTarget {
            channel_type: "teams".into(),
            chat_id: "19:abcdef@thread.tacv2".into(),
            token: String::new(),
            extra_id: Some("29:user-id".into()),
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "teams");
        assert_ne!(sender.channel_type(), "null");
    }

    /// The googlechat/teams arms always hand back a real sender regardless
    /// of whether credentials are actually configured (same shape as every
    /// other channel — `create_sender` is a cheap struct constructor, it
    /// never touches disk). The "not configured" signal must surface later,
    /// as a clear `Err` from an actual send attempt — never a silent `Ok`
    /// that looks like delivery succeeded.
    #[tokio::test]
    async fn googlechat_sender_send_text_fails_clearly_when_not_configured() {
        let home = tempfile::tempdir().unwrap();
        let sender = create_googlechat_sender(
            home.path().to_path_buf(),
            "spaces/AAAA".into(),
            String::new(),
        );
        let err = sender.send_text("hi").await.unwrap_err();
        assert!(
            !err.0.is_empty(),
            "expected a non-empty, explicit error message"
        );
    }

    /// Same "explicit failure, not silent success" behavior for Teams.
    #[tokio::test]
    async fn teams_sender_send_text_fails_clearly_when_not_configured() {
        let home = tempfile::tempdir().unwrap();
        let sender = create_teams_sender(
            home.path().to_path_buf(),
            "19:abcdef@thread.tacv2".into(),
            String::new(),
        );
        let err = sender.send_text("hi").await.unwrap_err();
        assert!(
            !err.0.is_empty(),
            "expected a non-empty, explicit error message"
        );
    }

    /// Cron/OTP token-resolution parity: wecom/dingtalk/googlechat/teams
    /// senders all build their credentials from global config
    /// (corpid+corpsecret+agentid / app key+secret / service-account JSON /
    /// Bot Framework app id+password), so a `<channel>_bot_token` lookup
    /// must not gate their delivery. Every token-bearing channel must NOT be
    /// flagged self-configuring, and each self-configuring channel must
    /// declare a config marker field for a clear is-it-configured check —
    /// this is what lets `cron_scheduler::deliver_response` skip its
    /// "no bot token configured" fail-closed check for these four channels
    /// instead of treating a fully-configured Google Chat / Teams channel as
    /// unset (same silent-drop family as the `create_sender` arms above,
    /// one step earlier in the call chain).
    #[test]
    fn self_configuring_channels_are_exactly_the_multi_field_credential_set() {
        assert!(sender_self_configures("wecom"));
        assert!(sender_self_configures("dingtalk"));
        assert!(sender_self_configures("googlechat"));
        assert!(sender_self_configures("teams"));
        for ch in [
            "telegram",
            "line",
            "discord",
            "slack",
            "whatsapp",
            "feishu",
            "webchat",
            "",
            // anchored matching: no substring surprises
            "wecom2",
            "xdingtalk",
            "xgooglechat",
            "teams2",
        ] {
            assert!(
                !sender_self_configures(ch),
                "{ch} must not be self-configuring"
            );
        }

        assert_eq!(self_config_marker_field("wecom"), Some("wecom_corp_secret"));
        assert_eq!(
            self_config_marker_field("dingtalk"),
            Some("dingtalk_app_secret")
        );
        assert_eq!(
            self_config_marker_field("googlechat"),
            Some("googlechat_service_account_json")
        );
        assert_eq!(
            self_config_marker_field("teams"),
            Some("teams_app_password")
        );
        assert_eq!(self_config_marker_field("telegram"), None);
    }

    #[test]
    fn factory_creates_webchat() {
        let target = ChannelTarget {
            channel_type: "webchat".into(),
            chat_id: "session-123".into(),
            token: String::new(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "webchat");
    }

    #[test]
    fn confirmation_reply_detection() {
        assert!(super::is_confirmation_reply("yes"));
        assert!(super::is_confirmation_reply("Y"));
        assert!(super::is_confirmation_reply("好"));
        assert!(super::is_confirmation_reply("確認"));
        assert!(super::is_confirmation_reply("繼續"));
        assert!(super::is_confirmation_reply("はい"));
        assert!(!super::is_confirmation_reply("no"));
        assert!(!super::is_confirmation_reply("取消"));
        assert!(!super::is_confirmation_reply("hello"));
    }

    #[tokio::test]
    async fn confirmation_resolve_flow() {
        // Register a confirmation
        let (tx, rx) = tokio::sync::oneshot::channel();
        super::confirmation_registry()
            .lock()
            .await
            .insert("test-user".into(), (0, tx));

        // Resolve it
        assert!(super::resolve_confirmation("test-user", "好").await);

        // Should have received true
        assert!(rx.await.unwrap());
    }

    #[test]
    fn denial_reply_detection() {
        assert!(super::is_denial_reply("no"));
        assert!(super::is_denial_reply("Cancel"));
        assert!(super::is_denial_reply("取消"));
        assert!(super::is_denial_reply("不要"));
        assert!(super::is_denial_reply("いいえ"));
        assert!(!super::is_denial_reply("yes"));
        assert!(!super::is_denial_reply("好"));
        assert!(!super::is_denial_reply("maybe later"));
    }

    #[tokio::test]
    async fn ambiguous_reply_leaves_confirmation_pending() {
        // L33: a non-affirmative, non-denial message must NOT consume the
        // pending confirmation.
        let (tx, _rx) = tokio::sync::oneshot::channel();
        super::confirmation_registry()
            .lock()
            .await
            .insert("amb-user".into(), (0, tx));

        // Ambiguous message → not resolved, still pending.
        assert!(!super::resolve_confirmation("amb-user", "什麼意思？").await);
        assert!(super::has_pending_confirmation("amb-user").await);

        // A clear denial now resolves it.
        assert!(super::resolve_confirmation("amb-user", "取消").await);
        assert!(!super::has_pending_confirmation("amb-user").await);
    }

    #[tokio::test]
    async fn concurrent_confirmation_not_clobbered() {
        // L33: a second confirmation for the same user is rejected rather than
        // silently overwriting the first.
        let user = "dup-user-l33";
        // Spawn the first waiter; it registers the slot on first poll.
        let h = tokio::spawn(async move { wait_for_confirmation(user, 5).await });
        // Spin until the slot is registered.
        let mut registered = false;
        for _ in 0..200 {
            if super::has_pending_confirmation(user).await {
                registered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(registered, "first confirmation never registered");
        // Second request must be rejected (slot already taken).
        let second = wait_for_confirmation(user, 1).await;
        assert!(second.is_err(), "second confirmation should be rejected");

        // Resolve the first so the background task completes.
        assert!(super::resolve_confirmation(user, "yes").await);
        assert!(h.await.unwrap().unwrap());
    }

    /// F6: a waiter whose future is dropped (a cancelled request) leaves no
    /// entry behind, so the next confirmation for that chat is not refused
    /// as "already pending".
    #[tokio::test]
    async fn a_dropped_waiter_leaves_no_pending_entry() {
        let user = "dropped-waiter-f6";
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            wait_for_confirmation(user, 30),
        )
        .await;
        assert!(waited.is_err(), "the outer timeout drops the waiting future");
        // Removal may run on a spawned task when the lock was busy.
        for _ in 0..100 {
            if !super::has_pending_confirmation(user).await
                && !super::confirmation_registry().lock().await.contains_key(user)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(!super::confirmation_registry().lock().await.contains_key(user));
        let h = tokio::spawn(async move { wait_for_confirmation(user, 5).await });
        let mut registered = false;
        for _ in 0..200 {
            if super::has_pending_confirmation(user).await {
                registered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(registered, "a new confirmation is accepted after the drop");
        assert!(super::resolve_confirmation(user, "yes").await);
        assert!(h.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn confirmation_timeout() {
        // Wait with very short timeout, no one resolves
        let result = super::wait_for_confirmation("nonexistent-user", 1).await;
        assert!(!result.unwrap()); // timeout = decline
    }

    #[test]
    fn webchat_sender_with_event_tx() {
        let (tx, _rx) = tokio::sync::broadcast::channel(16);
        let sender = create_webchat_sender("session-42".into(), tx);
        assert_eq!(sender.channel_type(), "webchat");
    }

    // -- W0-2: platform-level (not just transport-level) failure detection --

    #[test]
    fn slack_ok_true_passes() {
        assert!(super::require_slack_ok(r#"{"ok":true,"ts":"123"}"#).is_ok());
    }

    #[test]
    fn slack_ok_false_is_rejected_with_the_platform_error() {
        let err =
            super::require_slack_ok(r#"{"ok":false,"error":"channel_not_found"}"#).unwrap_err();
        assert!(err.0.contains("channel_not_found"), "{}", err.0);
    }

    #[test]
    fn slack_unparsable_body_fails_open() {
        // A response-shape change must not turn every send into a false
        // failure — only an explicit `ok:false` is treated as rejection.
        assert!(super::require_slack_ok("not json").is_ok());
    }

    #[test]
    fn feishu_code_zero_passes() {
        assert!(super::require_feishu_code_zero(r#"{"code":0,"msg":"success"}"#).is_ok());
    }

    #[test]
    fn feishu_nonzero_code_is_rejected_with_the_platform_error() {
        let err = super::require_feishu_code_zero(r#"{"code":230002,"msg":"chat not found"}"#)
            .unwrap_err();
        assert!(
            err.0.contains("230002") && err.0.contains("chat not found"),
            "{}",
            err.0
        );
    }

    #[test]
    fn feishu_missing_code_fails_open() {
        assert!(super::require_feishu_code_zero(r#"{"unexpected":true}"#).is_ok());
    }

    #[tokio::test]
    async fn feishu_document_requires_http_and_integer_code_on_both_requests() {
        let home = tempfile::tempdir().unwrap();
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let sender = FeishuSender {
            home_dir: home.path().to_owned(),
            access_token: provider.token.clone(),
            chat_id: "oc_documents".into(),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let files = "/open-apis/im/v1/files";
        let messages = "/open-apis/im/v1/messages";
        let valid_upload = json!({"code": 0, "data": {"file_key": "file_fixture"}});
        for (upload, message, count, success) in [
            (
                json!({"data": {"file_key": "file_fixture"}}),
                None,
                1,
                false,
            ),
            (
                json!({"code": "0", "data": {"file_key": "file_fixture"}}),
                None,
                1,
                false,
            ),
            (json!({"code": 0, "data": {"file_key": ""}}), None, 1, false),
            (
                json!({"__status": 503, "code": 0, "data": {"file_key": "file_fixture"}}),
                None,
                1,
                false,
            ),
            (valid_upload.clone(), Some(json!({})), 2, false),
            (valid_upload.clone(), Some(json!({"code": 0.0})), 2, false),
            (
                valid_upload.clone(),
                Some(json!({"__raw": "{invalid"})),
                2,
                false,
            ),
            (
                valid_upload.clone(),
                Some(json!({"__status": 429, "code": 0})),
                2,
                false,
            ),
            (valid_upload, Some(json!({"code": 0})), 2, true),
        ] {
            let before = provider.requests().len();
            provider.enqueue_response(files, upload);
            if let Some(message) = message {
                provider.enqueue_response(messages, message);
            }
            assert_eq!(
                sender
                    .send_document(b"fixture", "file.txt", "text/plain")
                    .await
                    .is_ok(),
                success,
            );
            assert_eq!(provider.requests().len(), before + count);
        }
    }

    #[test]
    fn factory_unknown_falls_back_to_null() {
        let target = ChannelTarget {
            channel_type: "unknown_channel".into(),
            chat_id: "x".into(),
            token: "t".into(),
            extra_id: None,
        };
        let sender = create_sender(&target, reqwest::Client::new());
        assert_eq!(sender.channel_type(), "null");
    }
}

struct PolicyBlockedSender { message: String }
#[async_trait]
impl ChannelSender for PolicyBlockedSender {
    async fn send_text(&self, _: &str) -> Result<(), ChannelSendError> { Err(ChannelSendError(self.message.clone())) }
    async fn send_photo(&self, _: &[u8], _: &str) -> Result<(), ChannelSendError> { Err(ChannelSendError(self.message.clone())) }
    async fn request_confirmation(&self, _: &str, _: Option<&[u8]>, _: u64) -> Result<bool, ChannelSendError> { Err(ChannelSendError(self.message.clone())) }
    fn channel_type(&self) -> &'static str { "policy_blocked" }
}

/// A successful send without a parseable receipt must never be retried.
pub(crate) fn text_receipt_ids(channel: &str, body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else { return Vec::new(); };
    // Thread quotes require the complete provider scope, never a bare ts/id.
    // Reuse ingress validation so send and quote receipt keys cannot diverge.
    if channel == "slack" {
        if value["ok"] != true { return Vec::new(); }
        let Some(team) = value["message"]["team"].as_str() else { return Vec::new(); };
        let payload = serde_json::json!({"team_id":team,"event":{
            "team":team,"channel":value["channel"],"ts":value["ts"],
            "thread_ts":value["message"]["thread_ts"]}});
        return crate::slack::slack_thread_receipt(&payload, team).into_iter().collect();
    }
    if channel == "feishu" {
        if value["code"] != 0 { return Vec::new(); }
        let event = serde_json::json!({"sender":value["data"]["sender"],"message":value["data"]});
        return crate::feishu::feishu_thread_receipt(&event).into_iter().collect();
    }
    if channel == "googlechat" {
        return value.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()]).unwrap_or_default();
    }
    let field = match channel { "line" => "sentMessages", "whatsapp" => "messages", _ => return Vec::new() };
    value.get(field).and_then(|v| v.as_array()).into_iter().flatten()
        .filter_map(|v| v.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned)).collect()
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    struct ContextSender(std::sync::Mutex<Vec<String>>);
    #[async_trait]
    impl ChannelSender for ContextSender {
        async fn send_text(&self, _: &str) -> Result<(), ChannelSendError> { panic!("context override must be used") }
        async fn send_text_context(&self, text: &str, kind: &str, reference: &str) -> Result<(), ChannelSendError> {
            self.0.lock().unwrap().push(format!("{kind}:{reference}:{text}"));
            if text == "fail" { return Err(ChannelSendError("failed".into())); }
            Ok(())
        }
        async fn send_photo(&self, _: &[u8], _: &str) -> Result<(), ChannelSendError> { Ok(()) }
        async fn request_confirmation(&self, _: &str, _: Option<&[u8]>, _: u64) -> Result<bool, ChannelSendError> { Ok(false) }
        fn channel_type(&self) -> &'static str { "test" }
    }
    #[tokio::test]
    async fn default_receipt_preserves_context_and_send_errors() {
        let sender = ContextSender(std::sync::Mutex::new(Vec::new()));
        assert!(sender.send_text_receipt("hello", "cron", "job").await.unwrap().is_empty());
        assert!(sender.send_text_receipt("fail", "cron", "job").await.is_err());
        assert_eq!(*sender.0.lock().unwrap(), vec!["cron:job:hello", "cron:job:fail"]);
    }

    #[test]
    fn text_receipts_three_platforms_and_missing_ids() {
        for (platform, body, expected) in [
            ("line", r#"{"sentMessages":[{"id":"1"},{"id":"2"}]}"#, vec!["1", "2"]),
            ("whatsapp", r#"{"messages":[{"id":"wamid.1"}]}"#, vec!["wamid.1"]),
            ("googlechat", r#"{"name":"spaces/a/messages/b"}"#, vec!["spaces/a/messages/b"]),
            ("line", "invalid", vec![]), ("line", r#"{"sentMessages":[{}, {"id":""}]}"#, vec![]),
            ("unknown", r#"{"messages":[{"id":"1"}]}"#, vec![]),
        ] { assert_eq!(text_receipt_ids(platform, body), expected); }
    }

    #[test]
    fn slack_and_feishu_text_receipts_preserve_quote_scope() {
        let slack = serde_json::json!({"ok":true,"channel":"C123","ts":"1760000000.000001",
            "message":{"team":"T123","text":"notice"}});
        let feishu = serde_json::json!({"code":0,"data":{"message_id":"om_notice","chat_id":"oc_chat",
            "sender":{"tenant_key":"tenant1","sender_type":"app","id":"app1"}}});
        assert_eq!(text_receipt_ids("slack", &slack.to_string()),
            [serde_json::json!(["T123","C123","1760000000.000001","1760000000.000001"]).to_string()]);
        assert_eq!(text_receipt_ids("feishu", &feishu.to_string()),
            [serde_json::json!(["tenant1","oc_chat","om_notice","","om_notice"]).to_string()]);
        for (platform, original, changes) in [
            ("slack", slack, vec![("/ok", serde_json::json!(false)),
                ("/message/team", serde_json::Value::Null), ("/channel", serde_json::json!("C123:other")),
                ("/ts", serde_json::json!(""))]),
            ("feishu", feishu, vec![("/code", serde_json::json!(999)),
                ("/data/sender/tenant_key", serde_json::Value::Null),
                ("/data/chat_id", serde_json::json!("oc_chat:other")), ("/data/message_id", serde_json::json!(""))]),
        ] {
            for (path, value) in changes {
                let mut response = original.clone();
                *response.pointer_mut(path).unwrap() = value;
                assert!(text_receipt_ids(platform, &response.to_string()).is_empty(), "{platform}/{path}");
            }
        }
    }

    #[tokio::test]
    async fn slack_and_feishu_notice_receipts_reach_thread_quote_ledger() {
        use crate::conversation_ledger::{delivery, quote, resolve_landing};
        use crate::session_notice::NoticeKind;
        for (channel, chat, session, response) in [
            ("slack", "C123", "slack:group:C123#agent:bot", serde_json::json!({"ok":true,
                "channel":"C123","ts":"1760000000.000001","message":{"team":"T123"}})),
            ("feishu", "oc_chat", "feishu:oc_chat#agent:bot", serde_json::json!({"code":0,
                "data":{"message_id":"om_notice","chat_id":"oc_chat","sender":{"tenant_key":"tenant1"}}})),
        ] {
            let home = tempfile::tempdir().unwrap();
            delivery::tests::seed(home.path(), "bot", session).await;
            let landing = resolve_landing(home.path(), channel, chat, None, Some("bot"), "bot", None).await.unwrap();
            let ids = text_receipt_ids(channel, &response.to_string());
            assert_eq!(ids.len(), 1);
            delivery::record_delivery(home.path(), Some(&landing), channel, NoticeKind::Reminder, "reminder", "", async {
                delivery::note_receipts(&ids);
                Ok::<_, ()>("已送出的提醒".into())
            }).await.unwrap();
            let context = quote::THREAD_QUOTE.scope(Some(quote::ThreadQuote {
                session: quote::base_conversation(session).into(), channel,
                receipt_id: ids[0].clone(), row: None, unavailable: true,
            }), quote::thread_context(home.path(), session)).await;
            assert!(context.contains("已送出的提醒"));
            assert!(context.contains(crate::channel_format::QUOTED_SELF_LABEL));
        }
    }
}
